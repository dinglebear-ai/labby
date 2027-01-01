use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use url::Url;
use zeroize::Zeroizing;

use super::super::{
    agent_messages::MessageEnrollment,
    codemode_notices::{NoticeError, NoticeRecipient},
};
use super::alerts::AlertKind;
use super::replay::{DEFAULT_MAX_EVENTS, EventCursor, MAX_EVENTS, ReplayRequest};

pub(crate) const EVENT_NAME: &str = "labby.notification.created";
pub(super) const MAX_SUBSCRIPTIONS: usize = 2_000;
pub(super) const MAX_PER_INBOX: i64 = 8;
pub(super) const ROTATION_MS: i64 = 300_000;
pub(super) const DEFAULT_TTL_MS: i64 = 3_600_000;
pub(super) const MAX_TTL_MS: i64 = 86_400_000;

/// Errors an MCP Events request can produce. Each maps to one SEP-3415 error
/// code in the protocol adapter.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum EventError {
    #[error(transparent)]
    Store(#[from] NoticeError),
    #[error("invalid event parameters")]
    Invalid,
    #[error("unknown event")]
    UnknownEvent,
    /// The caller's message session is not registered or has expired. This is
    /// not a missing subscription, so it keeps the store's `not_found` kind.
    #[error("notification inbox unavailable or expired")]
    UnknownSession,
    #[error("unsupported delivery mode")]
    Unsupported(&'static str),
    #[error("callback could not be verified")]
    Callback(&'static str),
    #[error("event capacity reached")]
    Exhausted(&'static str),
    #[error("Mcp-Name header does not match params.name")]
    HeaderMismatch,
}

impl From<rusqlite::Error> for EventError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

/// Delivery modes this route offers, in `events/list` order.
pub(crate) const DELIVERY_MODES: [&str; 3] = ["push", "poll", "webhook"];

fn known_event(name: &str) -> Result<EventKind, EventError> {
    if name == EVENT_NAME {
        return Ok(EventKind::Notice);
    }
    AlertKind::named(name)
        .map(EventKind::Alert)
        .ok_or(EventError::UnknownEvent)
}

/// Which of Labby's event types a request is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EventKind {
    /// `labby.notification.created`: whatever was published to the inbox.
    #[default]
    Notice,
    /// Something about Labby itself.
    Alert(AlertKind),
}

impl EventKind {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Notice => EVENT_NAME,
            Self::Alert(kind) => kind.name(),
        }
    }

    /// The type of a stored notice. An alert is stored under its own name as
    /// the source, which no other producer may use.
    pub(super) fn of_source(source: &str) -> Self {
        AlertKind::named(source).map_or(Self::Notice, Self::Alert)
    }
}

fn validate_cursor(cursor: Option<&str>) -> Result<(), EventError> {
    cursor.map_or(Ok(()), |raw| EventCursor::parse(raw).map(|_| ()))
}

#[derive(Clone, Debug)]
pub(super) struct EventOwnerBinding {
    pub recipient: NoticeRecipient,
    pub authority_key: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EventFilter {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_source"
    )]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub session_messages: bool,
    /// From the request's `name`, never from its arguments.
    #[serde(skip)]
    pub event: EventKind,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn present_source<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

impl EventFilter {
    pub fn validate(&self) -> Result<(), EventError> {
        if self.source.as_ref().is_some_and(|source| {
            source.is_empty()
                || source.len() > 64
                || source.chars().any(char::is_control)
                || AlertKind::named(source).is_some()
        }) {
            return Err(EventError::Invalid);
        }
        // Alerts take no arguments.
        if matches!(self.event, EventKind::Alert(_))
            && (self.source.is_some() || self.session_messages)
        {
            return Err(EventError::Invalid);
        }
        Ok(())
    }

    /// The stored source a webhook subscription is limited to.
    pub(super) fn stored_source(&self) -> Option<&str> {
        match self.event {
            EventKind::Notice => self.source.as_deref(),
            EventKind::Alert(kind) => Some(kind.name()),
        }
    }
}

#[derive(Clone)]
pub(super) struct SubscriptionTarget {
    pub url: Url,
    pub filter: EventFilter,
}

impl SubscriptionTarget {
    pub fn new(
        name: &str,
        mut filter: EventFilter,
        mode: &str,
        url: &str,
    ) -> Result<Self, EventError> {
        filter.event = known_event(name)?;
        match mode {
            "webhook" => {}
            "push" => return Err(EventError::Unsupported("push")),
            "poll" => return Err(EventError::Unsupported("poll")),
            _ => return Err(EventError::Invalid),
        }
        filter.validate()?;
        let url = parse_callback(url)?;
        Ok(Self { url, filter })
    }

    pub fn id(&self, recipient: &NoticeRecipient) -> Result<String, NoticeError> {
        let identity = serde_json::to_vec(&(
            "labby.event.subscription.v1",
            recipient.key()?,
            self.filter.event.name(),
            self.url.as_str(),
            &self.filter,
        ))
        .map_err(|_| NoticeError::Invalid)?;
        Ok(format!("sub_{}", hex::encode(Sha256::digest(identity))))
    }
}

/// Apply the local webhook callback rules to a subscription that is being
/// forwarded to an upstream server, so a proxied subscribe cannot point an
/// upstream at a destination Labby itself would refuse.
pub(crate) fn check_proxied_callback(raw: &str) -> Result<(), EventError> {
    parse_callback(raw).map(|_| ())
}

pub(super) fn parse_callback(raw: &str) -> Result<Url, EventError> {
    if raw.len() > 2_048 || raw.trim() != raw || raw.chars().any(char::is_control) {
        return Err(EventError::Callback("invalid_url"));
    }
    let url = Url::parse(raw).map_err(|_| EventError::Callback("invalid_url"))?;
    // Webhook receivers may carry a query token. Apply the canonical SSRF
    // validation to the same URL without the query, and never log either form.
    // Reject empty userinfo too (the URL parser canonicalizes it away).
    if raw.split_once("://").is_none_or(|(_, tail)| {
        tail.split(['/', '?', '#', '\\'])
            .next()
            .is_none_or(|host| host.is_empty() || host.contains('@'))
    }) {
        return Err(EventError::Callback("invalid_url"));
    }
    let mut target = url.clone();
    target.set_query(None);
    match labby_primitives::ssrf::parse_validated_https_url(target.as_str()) {
        Ok(_) => {}
        Err(labby_primitives::ssrf::SsrfError::Blocked(_)) => {
            return Err(EventError::Callback("destination_blocked"));
        }
        Err(_) => return Err(EventError::Callback("invalid_url")),
    }
    if let Some(url::Host::Domain(host)) = url.host() {
        labby_primitives::ssrf::check_host_not_private(host.trim_end_matches('.'))
            .map_err(|_| EventError::Callback("destination_blocked"))?;
    }
    if url.as_str().len() > 2_048 {
        return Err(EventError::Callback("invalid_url"));
    }
    Ok(url)
}

#[derive(Clone)]
pub(super) struct WebhookSecret(Zeroizing<Vec<u8>>);

impl std::fmt::Debug for WebhookSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WebhookSecret(<redacted>)")
    }
}

impl WebhookSecret {
    pub fn parse(input: &str) -> Result<Self, EventError> {
        let encoded = input
            .strip_prefix("whsec_")
            .filter(|s| s.len() <= 88)
            .ok_or(EventError::Invalid)?;
        let decoded = STANDARD
            .decode(encoded)
            .or_else(|_| STANDARD_NO_PAD.decode(encoded))
            .map_err(|_| EventError::Invalid)?;
        Self::from_bytes(decoded)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, EventError> {
        let bytes = Zeroizing::new(bytes);
        if !(24..=64).contains(&bytes.len()) {
            return Err(EventError::Invalid);
        }
        Ok(Self(bytes))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn fingerprint(&self) -> String {
        hex::encode(Sha256::digest(self.bytes()))
    }
}

pub(super) struct ValidatedSubscription {
    pub target: SubscriptionTarget,
    pub replay: ReplayRequest,
    pub enrollment: Option<MessageEnrollment>,
    pub sealed_key: Vec<u8>,
    pub key_fingerprint: String,
    pub expires: i64,
}

#[derive(Debug)]
pub(super) struct EventSubscription {
    pub id: String,
    pub inbox_id: String,
    pub expires: i64,
    pub replaced_authority: Option<String>,
    pub cursor: String,
    pub truncated: bool,
}

pub(super) fn timestamp(ms: i64) -> Result<String, NoticeError> {
    jiff::Timestamp::from_millisecond(ms)
        .map(|instant| instant.to_string())
        .map_err(|_| NoticeError::Invalid)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventsListParams {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default, rename = "_meta")]
    _meta: Option<rmcp::model::JsonObject>,
}

impl EventsListParams {
    /// List Labby's own event types. `delivery` is the subset of
    /// [`DELIVERY_MODES`] the calling transport can use.
    pub(crate) fn list(
        self,
        session_messages: bool,
        delivery: &[&str],
    ) -> Result<serde_json::Value, EventError> {
        if self.cursor.is_some() {
            return Err(EventError::Invalid);
        }
        let mut event = serde_json::json!({
            "name": EVENT_NAME,
            "description": "An advisory notice is published to your Labby inbox.",
            "delivery": delivery,
            "inputSchema": {
                "type": "object", "additionalProperties": false,
                "properties": {"source": {"type": "string", "minLength": 1, "maxLength": 64,
                    "description": "Only deliver notices with this exact source."}}
            },
            "payloadSchema": {
                "type": "object", "additionalProperties": false,
                "required": ["id","source","level","message","expires_at_unix_ms"],
                "properties": {"id":{"type":"string"},"source":{"type":"string"},
                    "level":{"enum":["info","warning"]},"message":{"type":"string"},
                    "expires_at_unix_ms":{"type":"integer"}}
            }
        });
        if session_messages {
            event["inputSchema"]["properties"]["session_messages"] = serde_json::json!({
                "type":"boolean",
                "description":"Deliver only references for this registered message session.",
                "default":false,
            });
            event["payloadSchema"]["properties"]["message_id"] = serde_json::json!({
                "type":"string",
                "description":"Read the full message through the messages tool with this session's proof.",
            });
        }
        let mut events = vec![event];
        events.extend(AlertKind::ALL.map(|kind| kind.describe(delivery)));
        Ok(serde_json::json!({"resultType":"complete","events":events}))
    }
}

#[derive(Default)]
enum RequestedTtl {
    #[default]
    Default,
    Millis(u64),
    NoExpiryRequested,
}

impl<'de> Deserialize<'de> for RequestedTtl {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Option::<u64>::deserialize(d).map(|v| v.map_or(Self::NoExpiryRequested, Self::Millis))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscribeDelivery {
    mode: String,
    url: String,
    #[serde(deserialize_with = "read_secret")]
    secret: Zeroizing<String>,
}

fn read_secret<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(d).map(Zeroizing::new)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventsSubscribeParams {
    name: String,
    #[serde(default)]
    arguments: EventFilter,
    delivery: SubscribeDelivery,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default, rename = "maxAgeMs")]
    max_age_ms: Option<u64>,
    #[serde(default, rename = "ttlMs")]
    ttl: RequestedTtl,
    #[serde(default, rename = "_meta")]
    _meta: Option<rmcp::model::JsonObject>,
}

impl EventsSubscribeParams {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn session_messages(&self) -> bool {
        self.arguments.session_messages
    }

    pub(super) fn validate(
        self,
    ) -> Result<(SubscriptionTarget, WebhookSecret, i64, ReplayRequest), EventError> {
        validate_cursor(self.cursor.as_deref())?;
        let ttl = match self.ttl {
            RequestedTtl::Default => DEFAULT_TTL_MS,
            RequestedTtl::Millis(0) => return Err(EventError::Invalid),
            RequestedTtl::Millis(ms) => ms.clamp(60_000, MAX_TTL_MS as u64) as i64,
            RequestedTtl::NoExpiryRequested => MAX_TTL_MS,
        };
        let target = SubscriptionTarget::new(
            &self.name,
            self.arguments,
            &self.delivery.mode,
            &self.delivery.url,
        )?;
        let replay = ReplayRequest {
            cursor: self.cursor,
            max_age_ms: self.max_age_ms,
            max_events: MAX_EVENTS,
            filter: target.filter.clone(),
        };
        Ok((
            target,
            WebhookSecret::parse(&self.delivery.secret)?,
            ttl,
            replay,
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnsubscribeDelivery {
    mode: String,
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventsUnsubscribeParams {
    name: String,
    #[serde(default)]
    arguments: EventFilter,
    delivery: UnsubscribeDelivery,
    #[serde(default, rename = "_meta")]
    _meta: Option<rmcp::model::JsonObject>,
}

impl EventsUnsubscribeParams {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn session_messages(&self) -> bool {
        self.arguments.session_messages
    }

    pub(super) fn validate(self) -> Result<SubscriptionTarget, EventError> {
        SubscriptionTarget::new(
            &self.name,
            self.arguments,
            &self.delivery.mode,
            &self.delivery.url,
        )
    }
}

/// `events/poll` parameters.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventsPollParams {
    pub(crate) name: String,
    #[serde(default)]
    arguments: EventFilter,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default, rename = "maxAgeMs")]
    max_age_ms: Option<u64>,
    #[serde(default, rename = "maxEvents")]
    max_events: Option<u32>,
    #[serde(default, rename = "_meta")]
    _meta: Option<rmcp::model::JsonObject>,
}

impl EventsPollParams {
    pub(crate) fn session_messages(&self) -> bool {
        self.arguments.session_messages
    }

    pub(crate) fn validate(mut self) -> Result<ReplayRequest, EventError> {
        self.arguments.event = known_event(&self.name)?;
        self.arguments.validate()?;
        validate_cursor(self.cursor.as_deref())?;
        let max_events = match self.max_events {
            None => DEFAULT_MAX_EVENTS,
            Some(0) => return Err(EventError::Invalid),
            Some(count) => count.min(MAX_EVENTS),
        };
        Ok(ReplayRequest {
            cursor: self.cursor,
            max_age_ms: self.max_age_ms,
            max_events,
            filter: self.arguments,
        })
    }
}

pub(crate) const DEFAULT_HEARTBEAT_MS: u64 = 30_000;
const MIN_HEARTBEAT_MS: u64 = 5_000;
const MAX_HEARTBEAT_MS: u64 = 300_000;

/// `events/stream` parameters.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventsStreamParams {
    pub(crate) name: String,
    #[serde(default)]
    arguments: EventFilter,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default, rename = "maxAgeMs")]
    max_age_ms: Option<u64>,
    #[serde(default, rename = "heartbeatMs")]
    heartbeat_ms: Option<u64>,
    #[serde(default, rename = "_meta")]
    _meta: Option<rmcp::model::JsonObject>,
}

impl EventsStreamParams {
    pub(crate) fn session_messages(&self) -> bool {
        self.arguments.session_messages
    }

    /// The replay request and the granted heartbeat interval.
    pub(crate) fn validate(mut self) -> Result<(ReplayRequest, u64), EventError> {
        self.arguments.event = known_event(&self.name)?;
        self.arguments.validate()?;
        validate_cursor(self.cursor.as_deref())?;
        let heartbeat = self
            .heartbeat_ms
            .unwrap_or(DEFAULT_HEARTBEAT_MS)
            .clamp(MIN_HEARTBEAT_MS, MAX_HEARTBEAT_MS);
        Ok((
            ReplayRequest {
                cursor: self.cursor,
                max_age_ms: self.max_age_ms,
                max_events: MAX_EVENTS,
                filter: self.arguments,
            },
            heartbeat,
        ))
    }
}

/// One SEP-3415 error, as the protocol adapters put it on the wire.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WireError {
    pub code: i32,
    pub message: String,
    pub data: Option<serde_json::Value>,
}

impl WireError {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        let mut error = serde_json::json!({"code": self.code, "message": self.message});
        if let Some(data) = &self.data {
            error["data"] = data.clone();
        }
        error
    }
}

pub(crate) const INVALID_PARAMS: i32 = -32_602;
pub(crate) const INTERNAL_ERROR: i32 = -32_603;
pub(crate) const HEADER_MISMATCH: i32 = -32_020;
pub(crate) const NOT_FOUND: i32 = -32_023;
pub(crate) const FORBIDDEN: i32 = -32_024;
pub(crate) const RESOURCE_EXHAUSTED: i32 = -32_025;
pub(crate) const UNSUPPORTED: i32 = -32_026;
pub(crate) const CALLBACK_ENDPOINT_ERROR: i32 = -32_027;

impl EventError {
    /// Map to the SEP-3415 error codes. Store errors keep their `kind` so
    /// clients can tell a retryable contended store from a hard failure.
    pub(crate) fn wire(self) -> WireError {
        use serde_json::json;
        let (code, data) = match self {
            Self::Invalid => (INVALID_PARAMS, None),
            Self::UnknownEvent => (NOT_FOUND, Some(json!({"kind": "event"}))),
            Self::UnknownSession => (NOT_FOUND, Some(json!({"kind": "not_found"}))),
            Self::Unsupported(value) => (
                UNSUPPORTED,
                Some(json!({"feature": "deliveryMode", "value": value})),
            ),
            Self::Exhausted(limit) => (RESOURCE_EXHAUSTED, Some(json!({"limit": limit}))),
            Self::HeaderMismatch => (HEADER_MISMATCH, None),
            Self::Callback(detail) => {
                let reason = match detail {
                    "invalid_url" | "destination_blocked" => {
                        return WireError {
                            code: INVALID_PARAMS,
                            message: "callback URL is not allowed".to_owned(),
                            data: Some(json!({"reason": detail})),
                        };
                    }
                    "busy" | "verification_unavailable" => {
                        return WireError {
                            code: INTERNAL_ERROR,
                            message: "callback verification is unavailable; retry later".to_owned(),
                            data: Some(json!({"kind": "unavailable", "reason": detail})),
                        };
                    }
                    "dns_failed" | "transport_error" => "connection_refused",
                    "payload_too_large" | "response_too_large" => "challenge_failed",
                    other => other,
                };
                return WireError {
                    code: CALLBACK_ENDPOINT_ERROR,
                    message: "CallbackEndpointError".to_owned(),
                    data: Some(json!({"reason": reason, "detail": detail})),
                };
            }
            Self::Store(error) => {
                let kind = error.kind();
                let code = match error {
                    NoticeError::Invalid => INVALID_PARAMS,
                    NoticeError::Identity | NoticeError::Forbidden | NoticeError::ReadOnly => {
                        FORBIDDEN
                    }
                    NoticeError::NotFound => NOT_FOUND,
                    NoticeError::Full => RESOURCE_EXHAUSTED,
                    NoticeError::Conflict
                    | NoticeError::Busy
                    | NoticeError::Unavailable
                    | NoticeError::Deadline => INTERNAL_ERROR,
                };
                let data = match error {
                    NoticeError::NotFound => json!({"kind": "subscription"}),
                    NoticeError::Full => json!({"kind": kind, "limit": "capacity"}),
                    _ => json!({"kind": kind}),
                };
                return WireError {
                    code,
                    message: error.to_string(),
                    data: Some(data),
                };
            }
        };
        WireError {
            code,
            message: self.to_string(),
            data,
        }
    }
}
