//! Line framing for ACP over stdio: one JSON-RPC 2.0 message per line.
//!
//! The runtime keeps every message as raw JSON so the mapper decides what it
//! becomes; this module only tells requests, notifications and responses
//! apart and builds the lines the host writes.

use serde_json::{Map, Value, json};

/// One line read from an adapter's stdout.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Incoming {
    /// Answer to a request the host sent.
    Response {
        /// The host's request id.
        id: u64,
        /// `Ok` is the result, `Err` the JSON-RPC error object.
        outcome: Result<Value, Value>,
    },
    /// Answer whose id the host never sent (not a host integer id).
    StrayResponse(Value),
    /// Agent-to-client request.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// Agent-to-client notification.
    Notification { method: String, params: Value },
    /// A line that is not a JSON-RPC message, kept as text.
    Invalid(String),
}

/// Classify one stdout line. Never fails: anything unrecognised is
/// [`Incoming::Invalid`] so that the caller can still surface it.
pub(super) fn classify(line: &str) -> Incoming {
    let Ok(Value::Object(mut message)) = serde_json::from_str::<Value>(line) else {
        return Incoming::Invalid(line.to_owned());
    };
    let params = message.remove("params").unwrap_or(Value::Null);
    match (message.remove("method"), message.remove("id")) {
        (Some(Value::String(method)), Some(id)) if !id.is_null() => {
            Incoming::Request { id, method, params }
        }
        (Some(Value::String(method)), _) => Incoming::Notification { method, params },
        (None, Some(id)) => {
            let outcome = match (message.remove("result"), message.remove("error")) {
                (_, Some(error)) => Err(error),
                (Some(result), None) => Ok(result),
                (None, None) => Err(error_object(
                    -32603,
                    "adapter reply lacks a result or error",
                )),
            };
            match id.as_u64() {
                Some(id) => Incoming::Response { id, outcome },
                None => {
                    Incoming::StrayResponse(json!({ "id": id, "outcome": outcome_value(outcome) }))
                }
            }
        }
        _ => Incoming::Invalid(line.to_owned()),
    }
}

fn outcome_value(outcome: Result<Value, Value>) -> Value {
    match outcome {
        Ok(result) => json!({ "result": result }),
        Err(error) => json!({ "error": error }),
    }
}

/// A request line from the host.
pub(super) fn request_line(id: u64, method: &str, params: &Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string()
}

/// A notification line from the host.
pub(super) fn notification_line(method: &str, params: &Value) -> String {
    json!({ "jsonrpc": "2.0", "method": method, "params": params }).to_string()
}

/// The host's answer to an agent-to-client request.
pub(super) fn response_line(id: &Value, outcome: &Result<Value, Value>) -> String {
    match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
    }
    .to_string()
}

/// A JSON-RPC error object.
pub(crate) fn error_object(code: i64, message: &str) -> Value {
    json!({ "code": code, "message": message })
}

/// The `sessionId` an adapter message is about, when it names one.
pub(super) fn session_id_of(params: &Value) -> Option<&str> {
    params.get("sessionId").and_then(Value::as_str)
}

/// `params` with `sessionId` set to the adapter's own session id. A host
/// caller passes host-side params; the adapter only knows its own ids.
pub(super) fn with_session_id(params: Value, provider_session_id: &str) -> Value {
    let mut object = match params {
        Value::Object(object) => object,
        Value::Null => Map::new(),
        other => return other,
    };
    object.insert(
        "sessionId".to_owned(),
        Value::String(provider_session_id.to_owned()),
    );
    Value::Object(object)
}

/// A stable key for an agent-to-client request id (number or string).
pub(super) fn request_key(id: &Value) -> String {
    id.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_each_message_kind() {
        assert_eq!(
            classify(r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#),
            Incoming::Response {
                id: 3,
                outcome: Ok(json!({ "ok": true }))
            }
        );
        assert_eq!(
            classify(r#"{"jsonrpc":"2.0","id":4,"error":{"code":-1,"message":"no"}}"#),
            Incoming::Response {
                id: 4,
                outcome: Err(json!({ "code": -1, "message": "no" }))
            }
        );
        assert_eq!(
            classify(
                r#"{"jsonrpc":"2.0","id":"q","method":"elicitation/create","params":{"a":1}}"#
            ),
            Incoming::Request {
                id: json!("q"),
                method: "elicitation/create".into(),
                params: json!({ "a": 1 })
            }
        );
        assert_eq!(
            classify(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s"}}"#),
            Incoming::Notification {
                method: "session/update".into(),
                params: json!({ "sessionId": "s" })
            }
        );
        assert!(matches!(
            classify(r#"{"id":"x","result":1}"#),
            Incoming::StrayResponse(_)
        ));
        assert_eq!(classify("not json"), Incoming::Invalid("not json".into()));
        assert_eq!(classify("[1,2]"), Incoming::Invalid("[1,2]".into()));
    }

    #[test]
    fn session_id_is_rewritten_for_the_adapter() {
        let params = with_session_id(json!({ "sessionId": "host", "prompt": [] }), "adapter");
        assert_eq!(params, json!({ "sessionId": "adapter", "prompt": [] }));
        assert_eq!(
            with_session_id(Value::Null, "a"),
            json!({ "sessionId": "a" })
        );
        assert_eq!(session_id_of(&params), Some("adapter"));
    }

    #[test]
    fn lines_are_valid_json_rpc() {
        let line = request_line(7, "session/prompt", &json!({}));
        assert_eq!(
            classify(&line),
            Incoming::Request {
                id: json!(7),
                method: "session/prompt".into(),
                params: json!({})
            }
        );
        let answer = response_line(&json!("q"), &Err(error_object(-32601, "nope")));
        let parsed: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(parsed["error"]["code"], -32601);
        assert_eq!(request_key(&json!("q")), "\"q\"");
        assert_ne!(request_key(&json!(1)), request_key(&json!("1")));
        assert!(notification_line("session/cancel", &json!({})).contains("session/cancel"));
    }
}
