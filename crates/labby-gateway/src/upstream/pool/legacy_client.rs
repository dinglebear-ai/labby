//! Client-handler wrapper used for legacy MCP initialization.
//!
//! The modern 2026-07-28 lifecycle carries the selected protocol version in
//! per-request metadata. Legacy `initialize` carries it in `ClientConfig`, so a
//! fallback connection must override only that field while preserving every
//! server-to-client callback implemented by the original handler.
//!
//! A legacy upstream also sends its notifications on the connection itself,
//! where a 2026-07-28 upstream sends them on `subscriptions/listen`. For a
//! pooled connection (unit handler `()`), [`PooledLegacyEvents`] turns those
//! notifications into the same [`UpstreamNotificationEvent`]s the listen
//! stream produces, once the connection is installed as the upstream's shared
//! connection. A pooled connection belongs to no downstream session, so it
//! refuses server-to-client requests with `method_not_found` and does not
//! advertise elicitation, sampling or roots at `initialize`. Progress goes to the
//! Code Mode call it names (see `pooled_progress.rs`) before it gets here; log
//! messages have no owner and are dropped.

use std::any::TypeId;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};

use rmcp::ClientHandler;
use rmcp::model::{ErrorData as McpError, *};
use rmcp::service::{MaybeSendFuture, NotificationContext, RequestContext, RoleClient};
use tokio::sync::broadcast;

use super::UpstreamPool;
use super::notifications::UpstreamNotificationEvent;

#[derive(Clone, Copy, Debug)]
enum ListKind {
    Tools,
    Prompts,
    Resources,
}

#[derive(Debug)]
struct PooledEventSink {
    upstream: String,
    events: broadcast::Sender<UpstreamNotificationEvent>,
}

#[derive(Debug, Default)]
struct PooledEventsState {
    sink: Option<PooledEventSink>,
    /// list_changed notifications that arrived before the connection was
    /// installed, replayed on attach so a change between the first listing
    /// and installation is not lost.
    missed: [bool; 3],
}

/// Where a pooled legacy connection publishes its notifications.
#[derive(Clone, Debug, Default)]
pub(in crate::upstream) struct PooledLegacyEvents {
    state: Arc<StdMutex<PooledEventsState>>,
}

impl PooledLegacyEvents {
    fn lock(&self) -> std::sync::MutexGuard<'_, PooledEventsState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Start publishing this connection's notifications for `upstream`.
    pub(super) fn attach(
        &self,
        upstream: &str,
        events: broadcast::Sender<UpstreamNotificationEvent>,
    ) {
        let mut state = self.lock();
        let missed = std::mem::take(&mut state.missed);
        for (kind, was_missed) in [ListKind::Tools, ListKind::Prompts, ListKind::Resources]
            .into_iter()
            .zip(missed)
        {
            if was_missed {
                drop(events.send(list_changed_event(upstream, kind)));
            }
        }
        state.sink = Some(PooledEventSink {
            upstream: upstream.to_string(),
            events,
        });
    }

    fn list_changed(&self, kind: ListKind) {
        let mut state = self.lock();
        match &state.sink {
            Some(sink) => drop(sink.events.send(list_changed_event(&sink.upstream, kind))),
            None => state.missed[kind as usize] = true,
        }
    }

    fn resource_updated(&self, native_uri: &str) {
        let state = self.lock();
        if let Some(sink) = &state.sink {
            drop(
                sink.events
                    .send(UpstreamNotificationEvent::ResourceUpdated {
                        upstream: sink.upstream.clone(),
                        uri: UpstreamPool::gateway_resource_uri(&sink.upstream, native_uri),
                    }),
            );
        }
    }

    fn extension(&self, mut notification: CustomNotification) {
        if super::extensions::is_core_method(
            notification.method.trim_start_matches("notifications/"),
        ) {
            return;
        }
        // A notification that names its request belongs to one caller's call
        // on this shared connection; broadcasting it would reach the others.
        if is_request_correlated(&notification) {
            tracing::debug!(
                method = %notification.method,
                "dropped a request-scoped extension notification from a pooled connection"
            );
            return;
        }
        let state = self.lock();
        if let Some(sink) = &state.sink {
            super::extensions::attribute_notification(&mut notification, &sink.upstream);
            drop(sink.events.send(UpstreamNotificationEvent::Extension {
                upstream: sink.upstream.clone(),
                notification: notification.into(),
            }));
        }
    }

    #[cfg(test)]
    pub(super) fn is_attached(&self) -> bool {
        self.lock().sink.is_some()
    }
}

/// Whether NOTIFICATION names the request it belongs to: a progress token or
/// a related request id in its `_meta` or its params.
fn is_request_correlated(notification: &CustomNotification) -> bool {
    const CORRELATION_KEYS: [&str; 3] = ["progressToken", "relatedRequestId", "requestId"];
    let meta = &notification.get_meta().0.0;
    let params = notification
        .params
        .as_ref()
        .and_then(serde_json::Value::as_object);
    CORRELATION_KEYS.iter().any(|key| {
        meta.contains_key(*key) || params.is_some_and(|params| params.contains_key(*key))
    })
}

fn list_changed_event(upstream: &str, kind: ListKind) -> UpstreamNotificationEvent {
    let upstream = upstream.to_string();
    match kind {
        ListKind::Tools => UpstreamNotificationEvent::ToolListChanged { upstream },
        ListKind::Prompts => UpstreamNotificationEvent::PromptListChanged { upstream },
        ListKind::Resources => UpstreamNotificationEvent::ResourceListChanged { upstream },
    }
}

#[derive(Clone, Debug)]
pub(in crate::upstream) struct VersionedClientHandler<H> {
    inner: H,
    protocol_version: ProtocolVersion,
    pooled: PooledLegacyEvents,
}

impl<H> VersionedClientHandler<H> {
    pub(super) fn new(inner: H, protocol_version: ProtocolVersion) -> Self {
        Self {
            inner,
            protocol_version,
            pooled: PooledLegacyEvents::default(),
        }
    }

    pub(super) fn inner(&self) -> &H {
        &self.inner
    }

    pub(super) fn pooled_events(&self) -> &PooledLegacyEvents {
        &self.pooled
    }
}

impl<H: 'static> VersionedClientHandler<H> {
    /// A unit handler means a pooled connection shared by every caller.
    fn is_pooled() -> bool {
        TypeId::of::<H>() == TypeId::of::<()>()
    }
}

#[allow(deprecated)]
impl<H: ClientHandler> ClientHandler for VersionedClientHandler<H> {
    fn ping(
        &self,
        context: RequestContext<RoleClient>,
    ) -> impl Future<Output = Result<(), McpError>> + MaybeSendFuture + '_ {
        self.inner.ping(context)
    }
    fn create_message(
        &self,
        params: CreateMessageRequestParams,
        context: RequestContext<RoleClient>,
    ) -> impl Future<Output = Result<CreateMessageResult, McpError>> + MaybeSendFuture + '_ {
        let pooled = Self::is_pooled();
        async move {
            if pooled {
                return Err(McpError::method_not_found::<CreateMessageRequestMethod>());
            }
            self.inner.create_message(params, context).await
        }
    }
    fn list_roots(
        &self,
        context: RequestContext<RoleClient>,
    ) -> impl Future<Output = Result<ListRootsResult, McpError>> + MaybeSendFuture + '_ {
        // Never answer with a fabricated empty list for a pooled connection.
        let pooled = Self::is_pooled();
        async move {
            if pooled {
                return Err(McpError::method_not_found::<ListRootsRequestMethod>());
            }
            self.inner.list_roots(context).await
        }
    }
    fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        context: RequestContext<RoleClient>,
    ) -> impl Future<Output = Result<ElicitResult, McpError>> + MaybeSendFuture + '_ {
        let pooled = Self::is_pooled();
        async move {
            if pooled {
                return Err(McpError::method_not_found::<ElicitationCreateRequestMethod>());
            }
            self.inner.create_elicitation(request, context).await
        }
    }
    fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleClient>,
    ) -> impl Future<Output = Result<CustomResult, McpError>> + MaybeSendFuture + '_ {
        self.inner.on_custom_request(request, context)
    }
    fn on_cancelled(
        &self,
        params: CancelledNotificationParam,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        self.inner.on_cancelled(params, context)
    }
    fn on_progress(
        &self,
        params: ProgressNotificationParam,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        self.inner.on_progress(params, context)
    }
    fn on_logging_message(
        &self,
        params: LoggingMessageNotificationParam,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        self.inner.on_logging_message(params, context)
    }
    fn on_resource_updated(
        &self,
        params: ResourceUpdatedNotificationParam,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        if Self::is_pooled() {
            self.pooled.resource_updated(&params.uri);
        }
        self.inner.on_resource_updated(params, context)
    }
    fn on_resource_list_changed(
        &self,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        if Self::is_pooled() {
            self.pooled.list_changed(ListKind::Resources);
        }
        self.inner.on_resource_list_changed(context)
    }
    fn on_tool_list_changed(
        &self,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        if Self::is_pooled() {
            self.pooled.list_changed(ListKind::Tools);
        }
        self.inner.on_tool_list_changed(context)
    }
    fn on_prompt_list_changed(
        &self,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        if Self::is_pooled() {
            self.pooled.list_changed(ListKind::Prompts);
        }
        self.inner.on_prompt_list_changed(context)
    }
    fn on_subscriptions_acknowledged(
        &self,
        params: SubscriptionsAcknowledgedNotificationParams,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        self.inner.on_subscriptions_acknowledged(params, context)
    }
    fn on_task_status(
        &self,
        params: TaskStatusNotificationParams,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        self.inner.on_task_status(params, context)
    }
    fn on_custom_notification(
        &self,
        notification: CustomNotification,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        if Self::is_pooled() {
            // rmcp moved the upstream's `_meta` into the context on receipt.
            let mut published = notification.clone();
            super::extensions::restore_notification_meta(
                &mut published,
                context.meta.clone(),
                &context.extensions,
            );
            self.pooled.extension(published);
        }
        self.inner.on_custom_notification(notification, context)
    }
    fn get_info(&self) -> ClientConfig {
        let mut info = self.inner.get_info();
        info.protocol_version = self.protocol_version.clone();
        if Self::is_pooled() {
            info.capabilities.elicitation = None;
            info.capabilities.sampling = None;
            info.capabilities.roots = None;
        }
        info
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_only_the_protocol_version() {
        let mut original = ClientConfig::default();
        original.client_info.name = "compat-client".to_string();
        original.client_info.version = "9.1.0".to_string();
        let original_capabilities = original.capabilities.clone();
        let wrapped = VersionedClientHandler::new(original, ProtocolVersion::V_2025_11_25);
        let info = wrapped.get_info();
        assert_eq!(info.protocol_version, ProtocolVersion::V_2025_11_25);
        assert_eq!(info.client_info.name, "compat-client");
        assert_eq!(info.client_info.version, "9.1.0");
        assert_eq!(info.capabilities, original_capabilities);
    }

    #[test]
    fn pooled_list_changed_before_install_is_replayed_on_attach() {
        let events = PooledLegacyEvents::default();
        events.list_changed(ListKind::Prompts);
        events.resource_updated("file:///dropped-before-attach");
        let (sender, mut receiver) = broadcast::channel(4);
        events.attach("legacy", sender);
        assert_eq!(
            receiver.try_recv().expect("replayed list_changed"),
            UpstreamNotificationEvent::PromptListChanged {
                upstream: "legacy".to_string()
            }
        );
        assert!(
            receiver.try_recv().is_err(),
            "only the list_changed replays"
        );
    }

    #[test]
    fn a_pooled_handler_never_advertises_client_input_capabilities() {
        let wrapped = VersionedClientHandler::new((), ProtocolVersion::V_2025_11_25);
        let capabilities = wrapped.get_info().capabilities;
        assert!(capabilities.elicitation.is_none());
        assert!(capabilities.sampling.is_none());
        assert!(capabilities.roots.is_none());
    }
}
