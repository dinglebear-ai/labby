//! The same answers from the Labbys and devices a person is signed in to.
//!
//! Each one answers for the person as it knows them, with its own names for
//! their accounts. One that does not answer is named in the result, and the
//! others' numbers stand without it.

use std::time::Duration;

use axum::http::StatusCode;
use futures::StreamExt as _;
use labby_agent_host::usage::ActivityReport;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{
    AgentHostDispatchContext, MAX_LINKED, NOW, Now, REPORT, SESSION, SESSIONS, SessionList,
    SessionPage, Sort, Sources, here, invalid, page,
};
use crate::dispatch::agent_host::usage::span;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::to_json;

/// How long another Labby has to answer. The page waits for the slowest.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);
/// Largest answer that is read.
const MAX_ANSWER: usize = 8 << 20;

/// Ask the Labby or device `name` alone.
pub(in crate::dispatch::agent_host) async fn ask(
    context: &AgentHostDispatchContext,
    name: &str,
    action: &str,
    params: &Value,
) -> Result<Value, ToolError> {
    let mut params = params.clone();
    if let Some(params) = params.as_object_mut() {
        // It answers for itself, and has other links.
        params.remove("labby");
        params.remove("linked");
        params.remove("confirm");
    }
    let is_device = |devices: &super::super::devices::Devices| {
        devices.names(&context.owner).iter().any(|one| one == name)
    };
    let asked = async {
        if let Ok(devices) = &context.devices
            && is_device(devices)
        {
            let (status, answer) = devices.call(&context.owner, name, action, &params).await?;
            return answered(name, status, answer);
        }
        ask_link(context, name, action, &params).await
    };
    let mut answer = tokio::time::timeout(ANSWER_LIMIT, asked)
        .await
        .map_err(|_| {
            unreachable(format!(
                "`{name}` did not answer within {} seconds",
                ANSWER_LIMIT.as_secs()
            ))
        })??;
    // Before anything is changed in it: it can hold whatever that Labby likes.
    check(action, &answer)?;
    let Some(fields) = answer.as_object_mut() else {
        return Err(odd(name));
    };
    fields.insert("labby".into(), name.into());
    // In a report `sessions` is a count.
    for list in [
        "sessions",
        "items",
        "problems",
        "left_alone",
        "events",
        "chats",
        "results",
    ] {
        let all = fields.get_mut(list).and_then(Value::as_array_mut);
        for one in all.into_iter().flatten() {
            let Some(one) = one.as_object_mut() else {
                return Err(odd(name));
            };
            one.insert("labby".into(), name.into());
        }
    }
    Ok(answer)
}

fn odd(name: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "agent_host_peer_refused".into(),
        message: format!("the Labby `{name}` answered with something this one cannot read"),
    }
}

fn unreachable(message: String) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "agent_host_peer_unreachable".into(),
        message,
    }
}

async fn ask_link(
    context: &AgentHostDispatchContext,
    name: &str,
    action: &str,
    params: &Value,
) -> Result<Value, ToolError> {
    let (request, _) = context.links.clone()?.request(name).await?;
    // The same address and sign-in as for its socket.
    let mut url = url::Url::parse(&request.uri().to_string())
        .map_err(|error| ToolError::internal_message(error.to_string()))?;
    let scheme = if url.scheme() == "wss" {
        "https"
    } else {
        "http"
    };
    url.set_scheme(scheme)
        .map_err(|()| ToolError::internal_message("a linked Labby's address has no scheme"))?;
    let mut headers = reqwest::header::HeaderMap::new();
    for (header, value) in request.headers() {
        let socket = header.as_str().starts_with("sec-websocket")
            || [
                reqwest::header::HOST,
                reqwest::header::CONNECTION,
                reqwest::header::UPGRADE,
            ]
            .contains(header);
        if !socket {
            headers.insert(header.clone(), value.clone());
        }
    }
    let client = reqwest::Client::builder()
        // A redirect would take the sign-in to another place.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(ANSWER_LIMIT)
        .build()
        .map_err(|error| ToolError::internal_message(error.to_string()))?;
    let sent = client
        .post(url)
        .headers(headers)
        .json(&json!({"action": action, "params": params}))
        .send()
        .await;
    let response = sent.map_err(|error| {
        unreachable(format!("`{name}` did not answer: {}", error.without_url()))
    })?;
    let status = response.status();
    let mut body = Vec::new();
    let mut parts = response.bytes_stream();
    while let Some(part) = parts.next().await {
        let part = part
            .map_err(|error| unreachable(format!("`{name}` broke off: {}", error.without_url())))?;
        if body.len() + part.len() > MAX_ANSWER {
            return Err(unreachable(format!("`{name}` sent too much to read")));
        }
        body.extend_from_slice(&part);
    }
    let answer = serde_json::from_slice(&body).unwrap_or(Value::Null);
    answered(name, status, answer)
}

/// What a Labby answered, or why it did not.
fn answered(name: &str, status: StatusCode, answer: Value) -> Result<Value, ToolError> {
    if status.is_success() && answer.is_object() {
        return Ok(answer);
    }
    let kind = answer["kind"].as_str().unwrap_or_default();
    let message = match (status.as_u16(), kind) {
        // An old one says so to an administrator, and refuses anyone else.
        (_, "unknown_action") => {
            format!("the Labby `{name}` is too old for this action: update it")
        }
        (401, _) => format!("the Labby `{name}` refused your sign-in there: sign in to it again"),
        (403, _) => format!(
            "the Labby `{name}` does not let you see this: you are no administrator there, or it is too old"
        ),
        (_, "") => format!("the Labby `{name}` answered with HTTP {}", status.as_u16()),
        _ => format!(
            "the Labby `{name}` could not answer: {}",
            answer["message"].as_str().unwrap_or(kind)
        ),
    };
    let known = ["invalid_param", "not_found"].contains(&kind);
    Err(ToolError::Sdk {
        sdk_kind: if known {
            kind.to_owned()
        } else {
            "agent_host_peer_refused".to_owned()
        },
        message,
    })
}

/// The answer of this Labby with those of every other one the person is
/// signed in to.
pub(super) async fn add_up(
    context: &AgentHostDispatchContext,
    sources: &Sources,
    action: &str,
    params: &Value,
) -> Result<Value, ToolError> {
    let mut params = params.clone();
    if let Some(params) = params.as_object_mut() {
        params.remove("linked");
    }
    let mut wanted = None;
    match action {
        // Everywhere the same time, wherever the clocks are.
        REPORT => {
            let (since, until, _) = span(&params)?;
            params["since"] = since.to_string().into();
            params["until"] = until.to_string().into();
        }
        SESSIONS => {
            let (limit, offset) = page(&params)?;
            let all = offset.saturating_add(limit);
            if all > MAX_LINKED {
                return Err(invalid(
                    "offset",
                    format!(
                        "a list over several Labbys goes to {MAX_LINKED} sessions: narrow it, or choose one Labby with `labby`"
                    ),
                ));
            }
            params["offset"] = 0.into();
            params["limit"] = all.into();
            wanted = Some((Sort::of(&params)?, limit, offset));
        }
        SESSION => {
            return Err(invalid(
                "linked",
                "one session is on one Labby: name it with `labby`",
            ));
        }
        _ => {}
    }
    let (names, unlisted) = others(context).await;
    let asked = names.iter().map(|name| ask(context, name, action, &params));
    let asked = futures::future::join_all(asked);
    let (own, others) = tokio::join!(here(context, sources, action, &params), asked);
    let own = own?;
    let mut labbys = vec![json!({"name": null, "ok": true})];
    labbys.extend(unlisted.map(
        |error| json!({"name": "linked Labbys", "ok": false, "message": error.user_message()}),
    ));
    let mut answers = Vec::new();
    for (name, answer) in names.iter().zip(others) {
        labbys.push(match &answer {
            Ok(_) => json!({"name": name, "ok": true}),
            Err(error) => {
                // Not more: an open page asks again and again, and shows it.
                tracing::debug!(
                    service = super::super::SERVICE,
                    action,
                    labby = name,
                    kind = error.kind(),
                    "a linked Labby did not answer for its sessions"
                );
                json!({"name": name, "ok": false, "message": error.user_message()})
            }
        });
        answers.extend(answer);
    }
    let mut result = match action {
        REPORT => reports(own, answers)?,
        SESSIONS => lists(own, answers, wanted)?,
        NOW => nows(own, answers)?,
        _ => own,
    };
    result["labbys"] = labbys.into();
    Ok(result)
}

/// The names of the Labbys and devices the person can ask, and why some may
/// be missing.
async fn others(context: &AgentHostDispatchContext) -> (Vec<String>, Option<ToolError>) {
    let mut names = Vec::new();
    let mut problem = None;
    if let Ok(links) = &context.links {
        match links.signed_in_to().await {
            Ok(signed_in) => names.extend(signed_in),
            Err(error) => problem = Some(error),
        }
    }
    if let Ok(devices) = &context.devices {
        names.extend(devices.names(&context.owner));
    }
    names.sort_unstable();
    names.dedup();
    (names, problem)
}

fn read<T: DeserializeOwned>(answer: Value) -> Result<T, ToolError> {
    serde_json::from_value(answer).map_err(|error| ToolError::Sdk {
        sdk_kind: "agent_host_peer_refused".into(),
        message: format!(
            "it is another version of Labby, whose answer this one cannot read ({error}): update both"
        ),
    })
}

fn check(action: &str, answer: &Value) -> Result<(), ToolError> {
    match action {
        REPORT => read::<ActivityReport>(answer.clone()).map(drop),
        SESSIONS => read::<SessionList>(answer.clone()).map(drop),
        NOW => read::<Now>(answer.clone()).map(drop),
        SESSION => read::<SessionPage>(answer.clone()).map(drop),
        _ => Ok(()),
    }
}

fn reports(own: Value, others: Vec<Value>) -> Result<Value, ToolError> {
    let (everyone, recording) = (own["everyone"].clone(), own["recording"].clone());
    let mut report: ActivityReport = read(own)?;
    for other in others {
        report.merge(read(other)?);
    }
    let mut report = to_json(report)?;
    report["everyone"] = everyone;
    report["recording"] = recording;
    Ok(report)
}

fn lists(
    own: Value,
    others: Vec<Value>,
    wanted: Option<(Sort, u64, u64)>,
) -> Result<Value, ToolError> {
    let mut list: SessionList = read(own)?;
    for other in others {
        let other: SessionList = read(other)?;
        list.total = list.total.saturating_add(other.total);
        list.recorded = list.recorded.saturating_add(other.recorded);
        list.items.extend(other.items);
    }
    if let Some((sort, limit, offset)) = wanted {
        sort.apply(&mut list.items);
        let skip = usize::try_from(offset).unwrap_or(usize::MAX);
        let take = usize::try_from(limit).unwrap_or(usize::MAX);
        list.items = list.items.into_iter().skip(skip).take(take).collect();
        list.offset = offset;
    }
    to_json(list)
}

fn nows(own: Value, others: Vec<Value>) -> Result<Value, ToolError> {
    let mut now: Now = read(own)?;
    for other in others {
        let other: Now = read(other)?;
        now.sessions.extend(other.sessions);
        now.left_alone.extend(other.left_alone);
        now.agents_running = now.agents_running.saturating_add(other.agents_running);
        now.agents_limit = now.agents_limit.saturating_add(other.agents_limit);
    }
    now.sessions
        .sort_by_key(|one| (one.live.phase, one.live.turn_started, one.live.quiet_ms));
    to_json(now)
}
