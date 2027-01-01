//! Telling apps when one of Labby's own live documents changes, such as the
//! gateway status, and saying so when a resource cannot be followed.
//!
//! The documents are compared, not their causes: whatever changes what one says
//! counts, and nothing here detects by itself that a server is down.

use rmcp::model::SubscriptionFilter;
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
#[cfg(feature = "gateway")]
use {
    crate::dispatch::agent_events::{
        EventAuthority, EventAuthorityDecision, EventAuthorizer, recheck_authority,
    },
    crate::mcp::context::{
        access_token_id_from_extensions, admin_only_upstreams_allowed, auth_context_from_extensions,
    },
    crate::mcp::file_stash::handed_over,
    crate::mcp::handlers_resources::admin_app_resources_visible,
    crate::mcp::peers::{LegacyPeerTarget, NotificationTarget},
    jiff::Timestamp,
    labby_gateway::gateway::operator_resources::{Observed, SERVERS_URI, is_live_document},
    labby_runtime::catalog_notify::SUBSCRIBABLE_META_KEY,
    rmcp::model::Resource,
    std::collections::HashMap,
    std::time::Duration,
    tokio::time::Instant,
};

use crate::mcp::server::LabMcpServer;
use labby_runtime::agent_error::AgentErrorContext;

/// How often a followed document is compared with what it said before.
#[cfg(feature = "gateway")]
const COMPARE: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5_000 });
/// Least time between two notices about one document. A server that drops in and
/// out can change the status many times a minute, and each notice makes an app
/// read all of it again.
#[cfg(feature = "gateway")]
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1_500 } else { 30_000 });
/// How often the caller's sign-in is checked, as for event streams.
#[cfg(feature = "gateway")]
const SIGN_IN: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 30_000 });
/// How long a caller is followed for whose sign-in cannot be checked again. The
/// app then opens another stream, which needs a sign-in that holds.
#[cfg(feature = "gateway")]
const UNCHECKED: Duration = Duration::from_millis(if cfg!(test) { 1_500 } else { 900_000 });
/// Most addresses that one refusal explains.
const EXPLAINED: usize = 5;

/// Why Labby does not tell about changes to `uri`, as the end of a sentence.
pub(crate) fn why_not_subscribable(uri: &str) -> &'static str {
    match uri {
        "lab://gateway/status" | "lab://gateway/limits" | "lab://capabilities" => {
            "it can be followed only at Labby's main address, not on a route of its own"
        }
        "lab://gateway/servers" => "this address shows no resources",
        uri if uri.starts_with("lab://gateway/") && uri.ends_with("/schema") => {
            "tool schemas are not followed; ask for `toolsListChanged`, or follow `lab://gateway/servers`"
        }
        uri if uri.starts_with("lab://upstream/") => {
            "no connected server that is visible here delivers updates for it now"
        }
        uri if uri.starts_with("stash://") => {
            "File Stash tells of changes only to signed-in apps that connect over HTTP, for addresses like `stash://me/files/<id>`"
        }
        uri if uri.starts_with("skill://") => {
            "skills are not followed one by one; ask for `resourcesListChanged`"
        }
        uri if uri == "lab://catalog"
            || uri.starts_with("lab://contracts/")
            || (uri.starts_with("lab://") && uri.ends_with("/actions"))
            || uri.starts_with("ui://lab/") =>
        {
            "it does not change while Labby runs"
        }
        _ => "Labby delivers no updates for it",
    }
}

fn refusal(kind: &str, message: String) -> ErrorData {
    super::agent_error::invalid_params(
        kind,
        message,
        None,
        &AgentErrorContext::for_service_action("labby", "subscriptions/listen"),
    )
}

/// Whether no Labby at all tells about changes to `uri`, whoever asks. The
/// stdio bridge knows this much before it asks the Labby behind it.
#[cfg(feature = "gateway")]
pub(crate) fn is_never_followed(uri: &str) -> bool {
    let of_labby = |prefix: &str| uri.starts_with(prefix);
    uri == "lab://catalog"
        || of_labby("lab://contracts/")
        || of_labby("ui://lab/")
        || of_labby("skill://")
        || (of_labby("lab://gateway/") && uri.ends_with("/schema"))
        || (of_labby("lab://") && !of_labby("lab://upstream/") && uri.ends_with("/actions"))
}

/// Which of Labby's live documents a caller may read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) enum OwnDocuments {
    /// Not known yet: it is asked when they listen.
    #[default]
    Unasked,
    None,
    /// `lab://gateway/servers`.
    Servers,
    All,
}

/// What an HTTP request's caller may follow.
#[derive(Clone, Debug, Default)]
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) struct NotedCaller {
    pub(crate) documents: OwnDocuments,
    /// What the main address shows this caller, if they are no administrator.
    pub(crate) member: Option<super::route_scope::McpRouteScope>,
}

tokio::task_local! {
    static OF_THIS_REQUEST: NotedCaller;
}

/// Where the main address looks up what members see. A route of its own shows
/// everyone the same and has none.
#[cfg(feature = "gateway")]
type Members = Option<std::sync::Arc<crate::dispatch::gateway::manager::GatewayManager>>;
#[cfg(not(feature = "gateway"))]
type Members = ();

/// Lets the handler that is made for an HTTP request know its caller before
/// rmcp acknowledges a subscription, which it does without asking for one.
#[cfg_attr(not(feature = "gateway"), allow(unused_variables))]
pub(crate) async fn note_caller(
    axum::extract::State(members): axum::extract::State<Members>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let (parts, body) = request.into_parts();
    let mut extensions = rmcp::model::Extensions::new();
    extensions.insert(parts.clone());
    let caller = NotedCaller {
        documents: OwnDocuments::of(&extensions),
        #[cfg(feature = "gateway")]
        member: match members {
            Some(manager)
                if !admin_only_upstreams_allowed(
                    auth_context_from_extensions(&extensions),
                    access_token_id_from_extensions(&extensions),
                ) =>
            {
                Some(super::route_scope::McpRouteScope::member_root(&manager).await)
            }
            _ => None,
        },
        #[cfg(not(feature = "gateway"))]
        member: None,
    };
    let request = axum::extract::Request::from_parts(parts, body);
    OF_THIS_REQUEST.scope(caller, next.run(request)).await
}

impl NotedCaller {
    /// What [`note_caller`] noted for the HTTP request that is served here.
    pub(crate) fn of_this_request() -> Self {
        OF_THIS_REQUEST.try_with(Self::clone).unwrap_or_default()
    }
}

impl OwnDocuments {
    #[cfg(not(feature = "gateway"))]
    fn of(_extensions: &rmcp::model::Extensions) -> Self {
        Self::None
    }

    #[cfg(feature = "gateway")]
    fn of(extensions: &rmcp::model::Extensions) -> Self {
        use super::bound_access::{ProjectExecutionBinding, project_execution_binding};
        if !matches!(
            project_execution_binding(extensions, std::time::SystemTime::now()),
            ProjectExecutionBinding::Legacy
        ) {
            Self::None
        } else if admin_app_resources_visible(auth_context_from_extensions(extensions)) {
            Self::All
        } else {
            Self::Servers
        }
    }
}

impl LabMcpServer {
    /// Why this caller is not told about changes to `uri`, and whether that is
    /// because they may not read it.
    #[cfg_attr(not(feature = "gateway"), allow(clippy::unused_self, unused_variables))]
    fn why_not_followed(
        &self,
        uri: &str,
        context: &RequestContext<RoleServer>,
    ) -> (&'static str, bool) {
        #[cfg(feature = "gateway")]
        if self.own_resource_subscribable(uri)
            && !self.may_follow_own(uri, OwnDocuments::of(&context.extensions))
        {
            return ("you may not read it", true);
        }
        (why_not_subscribable(uri), false)
    }

    /// Refuse a subscription of which nothing is left. One that is honored in
    /// part stays: its acknowledgment leaves out the rest.
    pub(crate) fn refuse_silent_subscription(
        &self,
        requested: &SubscriptionFilter,
        accepted: &SubscriptionFilter,
        context: &RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let asked = requested
            .resource_subscriptions
            .as_deref()
            .unwrap_or_default();
        let taken = accepted
            .resource_subscriptions
            .as_deref()
            .unwrap_or_default();
        if asked.len() > taken.len() {
            tracing::info!(
                surface = "mcp",
                service = "peers",
                action = "subscription.reduced",
                requested_resource_count = asked.len(),
                accepted_resource_count = taken.len(),
                "some requested resources cannot be followed; the acknowledgment leaves them out"
            );
        }
        if asked.is_empty() || *accepted != SubscriptionFilter::default() {
            return Ok(());
        }
        let mut message =
            "None of these resources can be followed, so this subscription ends.".to_owned();
        let mut kind = "invalid_param";
        for uri in asked.iter().take(EXPLAINED) {
            let (reason, forbidden) = self.why_not_followed(uri, context);
            message.push_str(&format!(" `{uri}`: {reason}."));
            if forbidden {
                kind = "forbidden";
            }
        }
        if asked.len() > EXPLAINED {
            message.push_str(&format!(" And {} more.", asked.len() - EXPLAINED));
        }
        Err(refusal(kind, message))
    }
}

#[cfg(feature = "gateway")]
impl LabMcpServer {
    /// Whether this route tells about changes to `uri`, one of Labby's own
    /// documents. Whether the caller may read it is asked when they listen.
    pub(crate) fn own_resource_subscribable(&self, uri: &str) -> bool {
        is_live_document(uri)
            && self.gateway_manager.is_some()
            && self.route_scope.exposes_resources()
            && (uri == SERVERS_URI || self.route_scope.is_root())
    }

    /// Whether this route tells `caller` about changes to `uri`, one of Labby's
    /// own documents. Who is not known yet is asked when they listen.
    pub(crate) fn may_follow_own(&self, uri: &str, caller: OwnDocuments) -> bool {
        self.own_resource_subscribable(uri)
            && match caller {
                OwnDocuments::Unasked | OwnDocuments::All => true,
                OwnDocuments::Servers => uri == SERVERS_URI,
                OwnDocuments::None => false,
            }
    }

    /// Say of Labby's own resources in a listing that they cannot be followed
    /// where that is so for this caller or for this kind of session.
    pub(crate) fn say_what_can_be_followed(
        &self,
        resources: &mut [Resource],
        context: &RequestContext<RoleServer>,
    ) {
        let caller = OwnDocuments::of(&context.extensions);
        let hears = !super::legacy_input::is_legacy_request(context)
            || self.legacy_sessions_have_persistent_peer();
        for resource in resources {
            let said = resource.meta.as_ref();
            let said = said.and_then(|meta| meta.0.get(SUBSCRIBABLE_META_KEY));
            // What a connected server says about its own stays as it is.
            if said != Some(&serde_json::Value::Bool(true))
                || resource.uri.starts_with("lab://upstream/")
            {
                continue;
            }
            let own = is_live_document(&resource.uri);
            if !hears || (own && !self.may_follow_own(&resource.uri, caller)) {
                super::native_metadata::mark_subscribable(resource, false);
            }
        }
    }

    /// Refuse to follow a document of Labby's that this caller may not read.
    /// Other addresses pass: they have checks of their own.
    pub(crate) fn check_own_resources(
        &self,
        uris: &[String],
        context: &RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let caller = OwnDocuments::of(&context.extensions);
        let mut own = uris.iter().filter(|uri| is_live_document(uri));
        match own.find(|uri| !self.may_follow_own(uri, caller)) {
            None => Ok(()),
            Some(uri) => Err(refusal(
                "forbidden",
                format!("You may not read `{uri}`, so you cannot follow it. Ask again without it."),
            )),
        }
    }

    /// What one of Labby's documents says to this caller, and since when.
    async fn observe_own_document(
        &self,
        uri: &str,
        context: &RequestContext<RoleServer>,
    ) -> Option<Observed> {
        let manager = self.gateway_manager.as_ref()?;
        if uri == SERVERS_URI {
            let scope = self.gateway_document_scope(context).await;
            let servers = manager.gateway_servers_doc_scoped(&scope).await.ok()?;
            return Some(manager.observe_operator_document(uri, &scope, &servers));
        }
        manager
            .observe_code_mode_operator_resource(
                uri,
                &self.operator_caller(context),
                &labby_codemode::ToolScope::default(),
            )
            .await
            .ok()
    }

    /// Since when one of Labby's documents says what it says to this caller.
    pub(crate) async fn own_document_changed(
        &self,
        uri: &str,
        context: &RequestContext<RoleServer>,
    ) -> Option<Timestamp> {
        let observed = self.observe_own_document(uri, context).await?;
        Some(observed.since)
    }

    /// Add to a listed resource when it last changed, if it is a live document.
    pub(crate) async fn with_own_document_date(
        &self,
        mut resource: Resource,
        context: &RequestContext<RoleServer>,
    ) -> Resource {
        if is_live_document(&resource.uri)
            && let Some(changed) = self.own_document_changed(&resource.uri, context).await
        {
            resource
                .annotations
                .get_or_insert_default()
                .last_modified
                .replace(changed.to_string());
        }
        resource
    }

    /// Tell `target` about changes to Labby's own documents that it listens for.
    /// Returns when its stream has to end: with an error once the caller may
    /// not read one any more, and without one when the app should open another.
    pub(crate) async fn follow_own_resources(
        &self,
        context: &RequestContext<RoleServer>,
        target: &NotificationTarget,
    ) -> Result<(), ErrorData> {
        let mut uris: Vec<String> = target
            .resource_subscriptions()
            .iter()
            .filter(|uri| is_live_document(uri))
            .cloned()
            .collect();
        uris.sort_unstable();
        uris.dedup();
        if uris.is_empty() {
            return std::future::pending().await;
        }
        let mut pace = Pace::default();
        let tell = async {
            while self
                .tell_own_changes(&uris, context, target, &mut pace)
                .await?
            {
                tokio::time::sleep(COMPARE).await;
            }
            Ok(())
        };
        tokio::select! {
            biased;
            ended = self.sign_in_ends(context) => ended,
            ended = tell => ended,
        }
    }

    /// Returns when a stream that CONTEXT opened has to end: with an error once
    /// the sign-in no longer holds, and without one when it cannot be checked,
    /// so that the app opens another.
    pub(crate) async fn sign_in_ends(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let authority = super::context::verified_identity_from_extensions(&context.extensions)
            .and_then(|identity| self.event_authority(identity, context))
            // Without its name, a grant cannot be told from another of the same
            // client, or there is none.
            .filter(|authority| match authority {
                EventAuthority::OAuth(grant) => grant.is_named(),
                _ => true,
            })
            .map(Reader);
        let Some(authority) = authority else {
            if auth_context_from_extensions(&context.extensions).is_none() {
                return std::future::pending().await;
            }
            tokio::time::sleep(UNCHECKED).await;
            return Ok(());
        };
        let mut misses = 0;
        loop {
            tokio::time::sleep(SIGN_IN).await;
            if recheck_authority(&authority, &mut misses).await.is_some() {
                return Err(refusal(
                    "forbidden",
                    "Your sign-in no longer holds, so this subscription ends.".to_owned(),
                ));
            }
        }
    }

    /// The same for a session that says later what it follows, until it closes.
    pub(crate) fn follow_own_resources_for_session(
        &self,
        context: &RequestContext<RoleServer>,
        session: LegacyPeerTarget,
    ) {
        if !session.start_following_own() {
            return;
        }
        let server = self.clone();
        let context = context.clone();
        tokio::spawn(async move {
            let target = NotificationTarget::LegacyPeer(session.clone());
            let mut pace = Pace::default();
            while !target.is_closed() {
                let mut uris = session.subscribed_resources();
                uris.retain(|uri| is_live_document(uri));
                pace.keep(&uris);
                match server
                    .tell_own_changes(&uris, &context, &target, &mut pace)
                    .await
                {
                    // An app that reads slowly is told the rest later.
                    Ok(_) => {}
                    // The session goes on, and only what it may not read ends.
                    Err(_) => {
                        let caller = server.for_caller(&context.extensions).await;
                        for uri in &uris {
                            let one = std::slice::from_ref(uri);
                            if caller.check_own_resources(one, &context).is_err() {
                                session.unsubscribe_resource(uri);
                            }
                        }
                    }
                }
                tokio::time::sleep(COMPARE).await;
            }
        });
    }

    /// Compare each of `uris` and tell about those that are due. Says whether
    /// everything was handed over.
    async fn tell_own_changes(
        &self,
        uris: &[String],
        context: &RequestContext<RoleServer>,
        target: &NotificationTarget,
        pace: &mut Pace,
    ) -> Result<bool, ErrorData> {
        // Routes and the servers on them can change while the app listens.
        let caller = self.for_caller(&context.extensions).await;
        caller.check_own_resources(uris, context)?;
        for uri in uris {
            let says = caller
                .observe_own_document(uri, context)
                .await
                .map(|observed| observed.fingerprint);
            if pace.due(uri, says, Instant::now())
                && !handed_over(target.notify_resource_updated(uri)).await
            {
                pace.still_owed(uri);
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The sign-in of someone who follows documents. An administrator sees more in
/// each, so the rights are asked too.
#[cfg(feature = "gateway")]
struct Reader(EventAuthority);

#[cfg(feature = "gateway")]
impl EventAuthorizer for Reader {
    fn check(&self) -> futures::future::BoxFuture<'_, EventAuthorityDecision> {
        use EventAuthorityDecision::{Current, RefreshRequired, Revoked};
        Box::pin(async {
            let decision = self.0.check().await;
            match &self.0 {
                // A grant outlives its access tokens, and with them the rights
                // of someone who is no administrator any more.
                EventAuthority::OAuth(grant) if decision == Current => {
                    match grant.renewable_email().await {
                        Ok(Some(_)) => Current,
                        Ok(None) => Revoked,
                        Err(_) => RefreshRequired,
                    }
                }
                _ => decision,
            }
        })
    }
}

/// What one listener was told about each document, and when.
#[cfg(feature = "gateway")]
#[derive(Default)]
struct Pace(HashMap<String, Told>);

#[cfg(feature = "gateway")]
struct Told {
    /// What the document said last; `None` while it cannot be read.
    says: Option<[u8; 32]>,
    changed: bool,
    at: Option<Instant>,
}

#[cfg(feature = "gateway")]
impl Pace {
    /// Whether to tell about `uri` now. A change within the pause after another
    /// is told at its end, even if it was undone by then: the app may have read
    /// the document in between.
    fn due(&mut self, uri: &str, says: Option<[u8; 32]>, now: Instant) -> bool {
        let Some(told) = self.0.get_mut(uri) else {
            let told = Told {
                says,
                changed: false,
                at: None,
            };
            self.0.insert(uri.to_owned(), told);
            // The document may have changed between the app's last read and now.
            return true;
        };
        if told.says != says {
            told.says = says;
            told.changed = true;
        }
        let due = told.changed && told.at.is_none_or(|at| now.duration_since(at) >= PAUSE);
        if due {
            told.changed = false;
            told.at = Some(now);
        }
        due
    }

    /// The notice about `uri` did not get through. It is tried again after the
    /// pause, so that notices do not pile up for an app that reads slowly.
    fn still_owed(&mut self, uri: &str) {
        if let Some(told) = self.0.get_mut(uri) {
            told.changed = true;
            told.at = Some(Instant::now());
        }
    }

    /// Forget all but `uris`.
    fn keep(&mut self, uris: &[String]) {
        self.0.retain(|uri, _| uris.contains(uri));
    }
}

#[cfg(test)]
mod tests;
