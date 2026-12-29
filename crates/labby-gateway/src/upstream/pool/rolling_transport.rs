//! Generation-owned wire admission for shared HTTP peers. Every clone of the
//! RMCP Peer shares this transport, including routes that bypass higher-level
//! capability wrappers. A matched wire reply proves only a local RPC answer.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
use rmcp::{
    RoleClient,
    model::{ClientNotification, ClientRequest, JsonRpcMessage, RequestId, ServerResult},
    service::{RxJsonRpcMessage, TxJsonRpcMessage},
    transport::Transport,
};

// Bound metadata even when a faulty peer never answers. Ordinary transport
// behavior is preserved on overflow, but that generation becomes unknown.
const MAX_PENDING: usize = 4096;

#[derive(Clone, Copy)]
enum Expected {
    Discover,
    Initialize,
    Ping,
    Complete,
    GetPrompt,
    ListPrompts,
    ListResources,
    ListResourceTemplates,
    ReadResource,
    ListTools,
    CallTool,
    ListSkills,
    GetSkill,
}

impl Expected {
    fn for_request(request: &ClientRequest) -> Option<Self> {
        Some(match request {
            ClientRequest::DiscoverRequest(_) => Self::Discover,
            ClientRequest::InitializeRequest(_) => Self::Initialize,
            ClientRequest::PingRequest(_) => Self::Ping,
            ClientRequest::CompleteRequest(_) => Self::Complete,
            ClientRequest::GetPromptRequest(request)
                if request.params.input_responses.is_none()
                    && request.params.request_state.is_none() =>
            {
                Self::GetPrompt
            }
            ClientRequest::ListPromptsRequest(_) => Self::ListPrompts,
            ClientRequest::ListResourcesRequest(_) => Self::ListResources,
            ClientRequest::ListResourceTemplatesRequest(_) => Self::ListResourceTemplates,
            ClientRequest::ReadResourceRequest(request)
                if request.params.input_responses.is_none()
                    && request.params.request_state.is_none() =>
            {
                Self::ReadResource
            }
            ClientRequest::ListToolsRequest(_) => Self::ListTools,
            ClientRequest::CallToolRequest(request)
                if request.params.input_responses.is_none()
                    && request.params.request_state.is_none() =>
            {
                Self::CallTool
            }
            ClientRequest::ListSkillsRequest(_) => Self::ListSkills,
            ClientRequest::GetSkillRequest(_) => Self::GetSkill,
            // Custom, subscriptions, native tasks and continuation operations
            // do not prove a finite ordinary request/answer lifecycle.
            _ => return None,
        })
    }

    fn accepts(self, result: &ServerResult) -> bool {
        fn complete(result_type: &Option<rmcp::model::ResultType>) -> bool {
            result_type
                .as_ref()
                .is_none_or(rmcp::model::ResultType::is_complete)
        }
        match (self, result) {
            (Self::Discover, ServerResult::DiscoverResult(_))
            | (Self::Initialize, ServerResult::InitializeResult(_))
            | (Self::Ping, ServerResult::EmptyResult(_)) => true,
            (Self::Complete, ServerResult::CompleteResult(r)) => complete(&r.result_type),
            (Self::GetPrompt, ServerResult::GetPromptResult(r)) => complete(&r.result_type),
            (Self::ListPrompts, ServerResult::ListPromptsResult(r)) => complete(&r.result_type),
            (Self::ListResources, ServerResult::ListResourcesResult(r)) => complete(&r.result_type),
            (Self::ListResourceTemplates, ServerResult::ListResourceTemplatesResult(r)) => {
                complete(&r.result_type)
            }
            (Self::ReadResource, ServerResult::ReadResourceResult(r)) => complete(&r.result_type),
            (Self::ListTools, ServerResult::ListToolsResult(r)) => complete(&r.result_type),
            (Self::CallTool, ServerResult::CallToolResult(r)) => complete(&r.result_type),
            (Self::ListSkills, ServerResult::ListSkillsResult(r)) => complete(&r.result_type),
            (Self::GetSkill, ServerResult::GetSkillResult(r)) => complete(&r.result_type),
            _ => false,
        }
    }
}

struct Pending {
    expected: Expected,
    token: Arc<()>,
    _lease: Arc<dyn RuntimeDrainLease>,
}

struct Ledger {
    source: Arc<dyn RuntimeDrainSource>,
    pending: Mutex<HashMap<RequestId, Pending>>,
}

impl Ledger {
    fn lock(&self) -> MutexGuard<'_, HashMap<RequestId, Pending>> {
        self.pending.lock().unwrap_or_else(|error| {
            self.source.mark_unknown();
            error.into_inner()
        })
    }

    fn begin(self: &Arc<Self>, item: &TxJsonRpcMessage<RoleClient>) -> Option<SendOwner> {
        // WorkerTransport::send performs local cancellation registration
        // synchronously, before its returned future polls. Admission MUST
        // precede even invoking that method.
        let lease = self.source.enter_transport()?;
        let mut owner = SendOwner {
            ledger: self.clone(),
            _lease: lease.clone(),
            request: None,
            sent: false,
        };
        match item {
            JsonRpcMessage::Request(request) => {
                let expected = Expected::for_request(&request.request);
                let inserted = if let Some(expected) = expected {
                    let mut pending = self.lock();
                    if pending.len() < MAX_PENDING && !pending.contains_key(&request.id) {
                        let token = Arc::new(());
                        pending.insert(
                            request.id.clone(),
                            Pending {
                                expected,
                                token: token.clone(),
                                _lease: lease,
                            },
                        );
                        owner.request = Some((request.id.clone(), token));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !inserted {
                    self.source.mark_unknown();
                }
            }
            // A legacy initialization notification is the one expected
            // finite unacknowledged handshake write. Everything else may
            // initiate or continue work outside ordinary request receipts.
            JsonRpcMessage::Notification(notification)
                if matches!(
                    &notification.notification,
                    ClientNotification::InitializedNotification(_)
                ) => {}
            _ => self.source.mark_unknown(),
        }
        Some(owner)
    }

    fn answer(&self, id: &RequestId, result: Option<&ServerResult>) -> bool {
        let pending = self.lock().remove(id);
        if let Some(pending) = pending {
            if !result.is_none_or(|result| pending.expected.accepts(result)) {
                self.source.mark_unknown();
            }
            // Mark an incompatible answer unknown before releasing its owner.
            drop(pending);
            true
        } else {
            false
        }
    }

    fn abandon(&self, request: Option<&(RequestId, Arc<()>)>) {
        self.source.mark_unknown();
        if let Some((id, token)) = request {
            let mut pending = self.lock();
            if pending
                .get(id)
                .is_some_and(|entry| Arc::ptr_eq(&entry.token, token))
            {
                pending.remove(id);
            }
        }
    }

    fn end(&self, clean: bool) {
        // Release receipts only once uncertainty has been withdrawn. No
        // caller can treat empty state after transport loss as clean evidence.
        let pending = std::mem::take(&mut *self.lock());
        if !clean || !pending.is_empty() {
            self.source.mark_unknown();
        }
        drop(pending);
    }

    fn inbound_unowned(&self) -> bool {
        // Unsolicited callbacks, malformed/unmatched replies, and notification
        // continuations must withdraw before handing them to the service.
        // On committed/quarantined refusal close the service transport rather
        // than admitting a new callback after the generation fence.
        let Some(_owner) = self.source.enter_transport() else {
            self.source.mark_unknown();
            tracing::warn!("upstream transport closed before unowned message delivery");
            return false;
        };
        self.source.mark_unknown();
        true
    }
}

struct SendOwner {
    ledger: Arc<Ledger>,
    _lease: Arc<dyn RuntimeDrainLease>,
    request: Option<(RequestId, Arc<()>)>,
    sent: bool,
}

impl Drop for SendOwner {
    fn drop(&mut self) {
        if !self.sent {
            self.ledger.abandon(self.request.as_ref());
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum RollingTransportError<E: std::error::Error> {
    #[error(transparent)]
    Inner(#[from] E),
    #[error("upstream transport admission is closed")]
    Closed,
}

pub(super) struct RollingTransport<T> {
    inner: T,
    ledger: Option<Arc<Ledger>>,
    closed: bool,
}

impl<T> RollingTransport<T> {
    pub(super) fn new(inner: T, source: Option<Arc<dyn RuntimeDrainSource>>) -> Self {
        Self {
            inner,
            ledger: source.map(|source| {
                Arc::new(Ledger {
                    source,
                    pending: Mutex::new(HashMap::new()),
                })
            }),
            closed: false,
        }
    }
}

impl<T> Drop for RollingTransport<T> {
    fn drop(&mut self) {
        if !self.closed
            && let Some(ledger) = &self.ledger
        {
            ledger.end(false);
        }
    }
}

impl<T: Transport<RoleClient>> Transport<RoleClient> for RollingTransport<T> {
    type Error = RollingTransportError<T::Error>;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let owner = if self.closed {
            None
        } else {
            self.ledger.as_ref().map(|ledger| ledger.begin(&item))
        };
        let refused = self.closed || matches!(&owner, Some(None));
        let future = (!refused).then(|| self.inner.send(item));
        let mut owner = owner.flatten();
        async move {
            let future = future.ok_or(RollingTransportError::Closed)?;
            let result = future.await.map_err(RollingTransportError::Inner);
            if result.is_ok()
                && let Some(owner) = owner.as_mut()
            {
                owner.sent = true;
            }
            drop(owner);
            result
        }
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        let message = self.inner.receive().await;
        let Some(ledger) = &self.ledger else {
            return message;
        };
        let Some(message) = message else {
            ledger.end(true);
            return None;
        };
        let matched = match &message {
            JsonRpcMessage::Response(response) => {
                ledger.answer(&response.id, Some(&response.result))
            }
            JsonRpcMessage::Error(error) => {
                error.id.as_ref().is_some_and(|id| ledger.answer(id, None))
            }
            _ => false,
        };
        if matched || ledger.inbound_unowned() {
            Some(message)
        } else {
            None
        }
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        let result = self
            .inner
            .close()
            .await
            .map_err(RollingTransportError::Inner);
        if let Some(ledger) = &self.ledger {
            ledger.end(result.is_ok());
        }
        self.closed = result.is_ok();
        result
    }
}

#[cfg(test)]
#[path = "rolling_transport_tests.rs"]
mod tests;
