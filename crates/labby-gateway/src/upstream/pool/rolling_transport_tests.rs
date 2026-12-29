use super::*;
use rmcp::model::{ErrorData, ListResourcesRequest, ListResourcesResult, PingRequest, Resource};
use std::{
    collections::VecDeque,
    io,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[derive(Default)]
struct Source {
    active: Arc<AtomicUsize>,
    closed: AtomicBool,
    unknown: AtomicBool,
}

struct Lease(Arc<AtomicUsize>);
impl RuntimeDrainLease for Lease {}
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
impl RuntimeDrainSource for Source {
    fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(self.active.clone())))
    }
    fn mark_accounted(&self) -> bool {
        unreachable!("a wire receipt is not complete source proof")
    }
    fn mark_unknown(&self) {
        self.unknown.store(true, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Fixture {
    constructed: Arc<AtomicUsize>,
    incoming: VecDeque<RxJsonRpcMessage<RoleClient>>,
}

impl Transport<RoleClient> for Fixture {
    type Error = io::Error;

    fn send(
        &mut self,
        _item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        // Model the pinned WorkerTransport's synchronous construction effect.
        self.constructed.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        self.incoming.pop_front()
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

fn resources_request(id: i64) -> TxJsonRpcMessage<RoleClient> {
    JsonRpcMessage::request(
        ClientRequest::ListResourcesRequest(ListResourcesRequest::default()),
        rmcp::model::NumberOrString::Number(id),
    )
}

fn resource_answer(id: i64) -> RxJsonRpcMessage<RoleClient> {
    JsonRpcMessage::response(
        ServerResult::ListResourcesResult(ListResourcesResult::with_all_items(vec![
            Resource::new("fixture://one", "one"),
        ])),
        rmcp::model::NumberOrString::Number(id),
    )
}

#[tokio::test]
async fn exact_typed_answer_retains_actual_admission_until_matching_id() {
    let source = Arc::new(Source::default());
    let mut fixture = Fixture::default();
    fixture.incoming.push_back(resource_answer(2));
    fixture.incoming.push_back(resource_answer(1));
    let mut transport = RollingTransport::new(fixture, Some(source.clone()));
    transport.send(resources_request(1)).await.unwrap();
    transport.send(resources_request(2)).await.unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 2);
    assert!(transport.receive().await.is_some());
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    assert!(transport.receive().await.is_some());
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    transport.close().await.unwrap();
    assert!(!source.unknown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn committed_refusal_does_not_construct_inner_send() {
    let source = Arc::new(Source::default());
    source.closed.store(true, Ordering::SeqCst);
    let fixture = Fixture::default();
    let constructed = fixture.constructed.clone();
    let mut transport = RollingTransport::new(fixture, Some(source.clone()));
    assert!(matches!(
        transport.send(resources_request(1)).await,
        Err(RollingTransportError::Closed)
    ));
    assert_eq!(constructed.load(Ordering::SeqCst), 0);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    transport.close().await.unwrap();
    assert!(!source.unknown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn unpolled_send_abandonment_withdraws_after_actual_construction() {
    let source = Arc::new(Source::default());
    let fixture = Fixture::default();
    let constructed = fixture.constructed.clone();
    let mut transport = RollingTransport::new(fixture, Some(source.clone()));
    let future = transport.send(resources_request(1));
    assert_eq!(constructed.load(Ordering::SeqCst), 1);
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    drop(future);
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    transport.close().await.unwrap();
}

#[tokio::test]
async fn mismatched_result_is_unknown_even_with_matching_id() {
    let source = Arc::new(Source::default());
    let mut fixture = Fixture::default();
    fixture.incoming.push_back(JsonRpcMessage::response(
        ServerResult::empty(()),
        rmcp::model::NumberOrString::Number(1),
    ));
    let mut transport = RollingTransport::new(fixture, Some(source.clone()));
    transport.send(resources_request(1)).await.unwrap();
    assert!(transport.receive().await.is_some());
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    transport.close().await.unwrap();
}

#[tokio::test]
async fn matched_protocol_error_is_local_terminal_but_transport_loss_is_not() {
    let source = Arc::new(Source::default());
    let mut fixture = Fixture::default();
    fixture.incoming.push_back(JsonRpcMessage::error(
        ErrorData::internal_error("fixture", None),
        Some(rmcp::model::NumberOrString::Number(1)),
    ));
    let mut transport = RollingTransport::new(fixture, Some(source.clone()));
    transport.send(resources_request(1)).await.unwrap();
    assert!(transport.receive().await.is_some());
    assert!(!source.unknown.load(Ordering::SeqCst));
    transport.send(resources_request(2)).await.unwrap();
    assert!(transport.receive().await.is_none());
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    transport.close().await.unwrap();
}

#[tokio::test]
async fn unowned_server_request_withdraws_before_delivery() {
    let source = Arc::new(Source::default());
    let mut fixture = Fixture::default();
    fixture.incoming.push_back(JsonRpcMessage::request(
        rmcp::model::ServerRequest::PingRequest(PingRequest::default()),
        rmcp::model::NumberOrString::Number(17),
    ));
    let mut transport = RollingTransport::new(fixture, Some(source.clone()));
    assert!(transport.receive().await.is_some());
    assert!(source.unknown.load(Ordering::SeqCst));
    transport.close().await.unwrap();
}

#[tokio::test]
async fn committed_unowned_message_withdraws_without_delivery() {
    let source = Arc::new(Source::default());
    source.closed.store(true, Ordering::SeqCst);
    let mut fixture = Fixture::default();
    fixture.incoming.push_back(JsonRpcMessage::request(
        rmcp::model::ServerRequest::PingRequest(PingRequest::default()),
        rmcp::model::NumberOrString::Number(17),
    ));
    let mut transport = RollingTransport::new(fixture, Some(source.clone()));
    assert!(transport.receive().await.is_none());
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    transport.close().await.unwrap();
}
