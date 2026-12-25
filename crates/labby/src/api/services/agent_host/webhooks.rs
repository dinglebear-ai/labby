//! `POST /webhooks/{address}`: requests that start runs of the agent host's
//! automations.
//!
//! Anyone can reach it; the agent host checks each request's signature. An
//! address nobody opened is refused before the body is read, and each request
//! has a size, a time and one of a few places.

use std::time::Duration;

use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use labby_agent_host::host::{Receipt, SignedWebhook, Webhooks};
use tokio::sync::Semaphore;

use crate::api::route_registry::{RouteAuth, RouteDescriptor, RouteGroup};

/// The event becomes part of a message to an agent, so more would not fit it.
const MAX_BODY_BYTES: usize = 256 << 10;
const BODY_TIME: Duration = Duration::from_secs(10);
/// Requests read or stored at once.
static PLACES: Semaphore = Semaphore::const_new(16);

pub fn public_routes() -> RouteGroup {
    RouteGroup::empty().route(
        public_descriptors()
            .into_iter()
            .next()
            .expect("webhook descriptor"),
        post(receive),
    )
}

pub(crate) fn public_descriptors() -> Vec<RouteDescriptor> {
    vec![
        RouteDescriptor::new(
            "POST",
            "/webhooks/{address}",
            "agent_host_webhook",
            "agent_host",
            RouteAuth::Public,
        )
        .private_no_store()
        .side_effects("a request signed with the webhook's key starts a run of its automation"),
    ]
}

async fn receive(Path(address): Path<String>, headers: HeaderMap, body: Body) -> Response {
    match crate::dispatch::agent_host::installation_webhooks() {
        Some(webhooks) => take(webhooks.as_ref(), &PLACES, &address, &headers, body).await,
        None => again(
            StatusCode::SERVICE_UNAVAILABLE,
            "the agent host is not running yet",
        ),
    }
}

async fn take(
    webhooks: &dyn Webhooks,
    places: &Semaphore,
    address: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let Ok(_place) = places.try_acquire() else {
        return again(StatusCode::TOO_MANY_REQUESTS, "too many requests at once");
    };
    if !webhooks.knows(address).await {
        return answer(StatusCode::NOT_FOUND, "no webhook has this address");
    }
    let read = tokio::time::timeout(BODY_TIME, axum::body::to_bytes(body, MAX_BODY_BYTES)).await;
    let body = match read {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => {
            return answer(
                StatusCode::PAYLOAD_TOO_LARGE,
                "the body is over 256 KiB or was cut off",
            );
        }
        Err(_) => {
            return answer(
                StatusCode::REQUEST_TIMEOUT,
                "the body did not come within 10 seconds",
            );
        }
    };
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let signed = SignedWebhook {
        id: text("webhook-id"),
        timestamp: text("webhook-timestamp"),
        signature: text("webhook-signature").or_else(|| text("x-hub-signature-256")),
    };
    match webhooks.receive(address, signed, &body).await {
        Receipt::Accepted => StatusCode::ACCEPTED.into_response(),
        Receipt::Ignored => StatusCode::NO_CONTENT.into_response(),
        Receipt::Unknown => answer(StatusCode::NOT_FOUND, "no webhook has this address"),
        Receipt::Forged => answer(
            StatusCode::UNAUTHORIZED,
            "the signature or its time is not valid",
        ),
        Receipt::Unreadable(why) => answer(StatusCode::BAD_REQUEST, why),
        Receipt::Busy => again(StatusCode::TOO_MANY_REQUESTS, "too many events lately"),
        Receipt::Unavailable => again(
            StatusCode::SERVICE_UNAVAILABLE,
            "the event could not be stored",
        ),
    }
}

fn answer(status: StatusCode, why: &'static str) -> Response {
    (status, why).into_response()
}

/// Ask the sender to try later.
fn again(status: StatusCode, why: &'static str) -> Response {
    (status, [(header::RETRY_AFTER, "60")], why).into_response()
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;

    use labby_agent_host::OwnerId;
    use labby_agent_host::host::OpenedWebhook;

    use super::*;

    /// Knows the address `a`, answers as told and keeps what it was given.
    struct Stand {
        answer: Receipt,
        got: Mutex<Vec<(Option<String>, usize)>>,
    }

    type Answer<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

    impl Webhooks for Stand {
        fn knows<'a>(&'a self, address: &'a str) -> Answer<'a, bool> {
            Box::pin(async move { address == "a" })
        }

        fn receive<'a>(
            &'a self,
            _: &'a str,
            signed: SignedWebhook<'a>,
            body: &'a [u8],
        ) -> Answer<'a, Receipt> {
            let got = (signed.signature.map(str::to_owned), body.len());
            self.got.lock().unwrap().push(got);
            Box::pin(async { self.answer })
        }

        fn open<'a>(
            &'a self,
            _: &'a OwnerId,
            _: &'a str,
            _: &'a str,
        ) -> Answer<'a, labby_agent_host::Result<OpenedWebhook>> {
            Box::pin(async { Err(labby_agent_host::AgentHostError::Forbidden) })
        }
    }

    async fn send(stand: &Stand, address: &str, header: &'static str, body: Body) -> Response {
        let headers = HeaderMap::from_iter([(
            header::HeaderName::from_static(header),
            header::HeaderValue::from_static("s"),
        )]);
        take(stand, &Semaphore::new(1), address, &headers, body).await
    }

    fn stand(answer: Receipt) -> Stand {
        Stand {
            answer,
            got: Mutex::default(),
        }
    }

    #[tokio::test]
    async fn each_receipt_tells_the_sender_what_to_do() {
        for (receipt, status, later) in [
            (Receipt::Accepted, 202, false),
            (Receipt::Ignored, 204, false),
            (Receipt::Unknown, 404, false),
            (Receipt::Forged, 401, false),
            (Receipt::Unreadable("why"), 400, false),
            (Receipt::Busy, 429, true),
            (Receipt::Unavailable, 503, true),
        ] {
            let sent = send(&stand(receipt), "a", "webhook-signature", Body::from("{}")).await;
            assert_eq!(sent.status().as_u16(), status);
            assert_eq!(sent.headers().contains_key(header::RETRY_AFTER), later);
        }
    }

    #[tokio::test]
    async fn a_body_is_read_only_for_a_known_address_and_only_so_much() {
        let stand = stand(Receipt::Accepted);
        let unread = Body::from_stream(futures::stream::once(async {
            assert!(false, "the body was read");
            Ok::<_, std::io::Error>("x")
        }));
        let sent = send(&stand, "b", "webhook-signature", unread).await;
        assert_eq!(sent.status(), StatusCode::NOT_FOUND);
        let much = Body::from(vec![b' '; MAX_BODY_BYTES + 1]);
        let sent = send(&stand, "a", "webhook-signature", much).await;
        assert_eq!(sent.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(stand.got.lock().unwrap().is_empty());
        let most = Body::from(vec![b' '; MAX_BODY_BYTES]);
        send(&stand, "a", "x-hub-signature-256", most).await;
        let got = stand.got.lock().unwrap().clone();
        assert_eq!(got, [(Some("s".to_owned()), MAX_BODY_BYTES)]);
    }

    #[tokio::test]
    async fn only_so_many_requests_are_taken_at_once() {
        let full = Semaphore::new(0);
        let stand = stand(Receipt::Accepted);
        let sent = take(&stand, &full, "a", &HeaderMap::new(), Body::empty()).await;
        assert_eq!(sent.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(stand.got.lock().unwrap().is_empty());
    }

    /// A slow sender does not keep its place.
    #[tokio::test(start_paused = true)]
    async fn a_body_that_does_not_come_is_given_up() {
        let never = Body::from_stream(futures::stream::pending::<Result<String, std::io::Error>>());
        let sent = send(&stand(Receipt::Accepted), "a", "webhook-signature", never).await;
        assert_eq!(sent.status(), StatusCode::REQUEST_TIMEOUT);
    }
}
