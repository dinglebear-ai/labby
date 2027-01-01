//! A connected server's own tasks, for calls that Code Mode makes.
//!
//! A server with the Tasks extension may answer a call with a task and go on
//! without the request. Code Mode says that it can take one, then waits for
//! the task here, so the script sees an ordinary answer. The call is sent
//! once: a lost poll is repeated, the call never.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use labby_codemode::recorder::{CallEnd, RECORDED_RESULT_BYTES, RecordedCall, recorded_text};
use labby_codemode::{CodeModeInputRequests, RunInput};
use labby_runtime::gateway_config::UpstreamConfig;
use rmcp::model::{
    CallToolResult, CancelTaskParams, CancelTaskRequest, ClientRequest, CreateTaskResult,
    ErrorData, GetTaskParams, GetTaskRequest, InputRequests, ProtocolVersion, RequestMetaObject,
    ServerResult, TaskPayload, UpdateTaskParams, UpdateTaskRequest,
};
use rmcp::service::{Peer, PeerRequestOptions};
use rmcp::{RoleClient, ServiceError};
use serde_json::Value;

use super::UpstreamPool;
use super::capability_call::CapabilityCallError;
use super::checked_call_input::InputCallError;
use super::helpers::{estimate_task_response_size, max_response_bytes};
use super::relay_cancellation::CANCELLATION_DELIVERY_TIMEOUT;

const DEFAULT_POLL: Duration = Duration::from_secs(1);
const MIN_POLL: Duration = Duration::from_millis(100);
/// A server may refuse polls that come more often than it asked for, so this is
/// only against one that would never be asked again.
const MAX_POLL: Duration = Duration::from_mins(1);
/// Polls in a row that may fail before the task counts as lost.
const MAX_LOST_POLLS: u32 = 4;

/// Whether the server behind `peer` may answer a call with a task.
pub(super) fn offers_tasks(peer: &Peer<RoleClient>) -> bool {
    peer.peer_info().is_some_and(|info| {
        info.protocol_version >= ProtocolVersion::V_2026_07_28 && info.capabilities.supports_tasks()
    })
}

/// Say in `meta` that this call may be answered with a task.
pub(super) fn with_tasks_declaration(meta: Option<RequestMetaObject>) -> RequestMetaObject {
    let mut meta = meta.unwrap_or_default();
    let mut capabilities = meta.client_capabilities().unwrap_or_default();
    capabilities
        .extensions
        .get_or_insert_with(Default::default)
        .insert(
            rmcp::model::TASKS_EXTENSION_ID.to_owned(),
            serde_json::Map::new(),
        );
    meta.set_client_capabilities(capabilities);
    meta
}

/// Tells the server to stop a task nobody waits for any more.
struct CancelTaskOnDrop {
    peer: Option<Peer<RoleClient>>,
    upstream: String,
    task_id: String,
    meta: RequestMetaObject,
}

impl Drop for CancelTaskOnDrop {
    fn drop(&mut self) {
        let (Some(peer), Ok(runtime)) = (self.peer.take(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        let upstream = std::mem::take(&mut self.upstream);
        let request = ClientRequest::CancelTaskRequest(CancelTaskRequest::new(
            CancelTaskParams::new(std::mem::take(&mut self.task_id)),
        ));
        let meta = std::mem::take(&mut self.meta);
        runtime.spawn(async move {
            let sent =
                tokio::time::timeout(CANCELLATION_DELIVERY_TIMEOUT, send(&peer, request, &meta))
                    .await;
            match sent {
                Ok(Ok(_)) => tracing::debug!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "codemode.task.cancel",
                    upstream,
                    "told the upstream to cancel an abandoned task"
                ),
                Ok(Err(error)) => tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "codemode.task.cancel",
                    kind = "upstream_error",
                    upstream,
                    error = %error,
                    "could not tell the upstream to cancel an abandoned task"
                ),
                Err(_) => tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "codemode.task.cancel",
                    kind = "timeout",
                    upstream,
                    "timed out telling the upstream to cancel an abandoned task"
                ),
            }
        });
    }
}

async fn send(
    peer: &Peer<RoleClient>,
    request: ClientRequest,
    meta: &RequestMetaObject,
) -> Result<ServerResult, ServiceError> {
    peer.send_request_with_option(
        request,
        PeerRequestOptions::no_options().with_meta(meta.clone()),
    )
    .await?
    .await_response()
    .await
}

/// Why one request about a task brought nothing.
enum TaskRequestError {
    /// Worth asking again.
    Lost(String),
    /// The server does not know the task, or its answer is of no use.
    Refused(String),
}

impl TaskRequestError {
    fn into_message(self) -> String {
        match self {
            Self::Lost(message) | Self::Refused(message) => message,
        }
    }
}

/// One server whose task is waited for.
struct TaskServer<'a> {
    pool: &'a UpstreamPool,
    upstream: &'a str,
    peer: &'a Peer<RoleClient>,
    /// Declares the Tasks extension, which each request about a task must.
    meta: RequestMetaObject,
}

impl TaskServer<'_> {
    /// Send one request about the task under the upstream's call limit. It is
    /// not a tool call, so it counts in no usage figure.
    async fn ask(&self, request: ClientRequest) -> Result<ServerResult, TaskRequestError> {
        // Waiting for a free place says nothing about the server.
        let _permit = self
            .pool
            .acquire_upstream_call_permit(self.upstream)
            .await
            .map_err(TaskRequestError::Lost)?;
        let exchange = async {
            send(self.peer, request, &self.meta)
                .await
                .map_err(|error| match error {
                    ServiceError::McpError(ref data)
                        if data.code == rmcp::model::ErrorCode::INVALID_PARAMS
                            || data.code == rmcp::model::ErrorCode::METHOD_NOT_FOUND =>
                    {
                        TaskRequestError::Refused(error.to_string())
                    }
                    ServiceError::UnexpectedResponse | ServiceError::ResponseTooLarge { .. } => {
                        TaskRequestError::Refused(error.to_string())
                    }
                    error => TaskRequestError::Lost(error.to_string()),
                })
        };
        tokio::time::timeout(self.pool.request_timeout, exchange)
            .await
            .unwrap_or_else(|_| Err(TaskRequestError::Lost("no answer in time".to_owned())))
    }

    async fn get(&self, task_id: &str) -> Result<(TaskPayload, Duration), TaskRequestError> {
        let request =
            ClientRequest::GetTaskRequest(GetTaskRequest::new(GetTaskParams::new(task_id)));
        let ServerResult::GetTaskResult(result) = self.ask(request).await? else {
            return Err(TaskRequestError::Refused(
                "the answer is not a task".to_owned(),
            ));
        };
        let size = estimate_task_response_size(&result);
        let limit = max_response_bytes();
        if size > limit {
            return Err(TaskRequestError::Refused(format!(
                "its result has {size} bytes, above the limit of {limit}"
            )));
        }
        let poll = poll_interval(result.task.task.poll_interval_ms);
        Ok((result.task.payload, poll))
    }

    fn lost(&self, error: TaskRequestError) -> InputCallError {
        InputCallError::Capability(CapabilityCallError::Protocol {
            message: format!(
                "upstream `{}` took the call as a task, and Labby lost track of it ({}). The \
                 tool may have run, in whole or in part. Labby did not repeat the call",
                self.upstream,
                error.into_message()
            ),
        })
    }
}

fn poll_interval(asked_ms: Option<u64>) -> Duration {
    asked_ms
        .map_or(DEFAULT_POLL, Duration::from_millis)
        .clamp(MIN_POLL, MAX_POLL)
}

/// Wait for `created` and return what the call would have returned. Questions
/// of the task go to the person through `input`. Dropping the future cancels
/// the task.
pub(super) async fn finish_task(
    pool: &UpstreamPool,
    upstream: &str,
    peer: &Peer<RoleClient>,
    created: CreateTaskResult,
    input: Option<(&RunInput, &str)>,
) -> Result<CallToolResult, InputCallError> {
    let server = TaskServer {
        pool,
        upstream,
        peer,
        meta: with_tasks_declaration(None),
    };
    let task_id = created.task.task_id;
    let mut guard = CancelTaskOnDrop {
        peer: Some(peer.clone()),
        upstream: upstream.to_owned(),
        task_id: task_id.clone(),
        meta: server.meta.clone(),
    };
    tracing::info!(
        surface = "dispatch",
        service = "code_mode",
        action = "codemode.task.wait",
        upstream,
        "an upstream took a Code Mode call as a task"
    );
    if let Some(call) = RecordedCall::current() {
        call.became_task(upstream, &task_id).await;
    }
    let mut poll = poll_interval(created.task.poll_interval_ms);
    let mut lost = 0_u32;
    // Answers by the task's own key. A key is asked once, also when its
    // answer has to be sent again.
    let mut answers: HashMap<String, Value> = HashMap::new();
    loop {
        tokio::time::sleep(poll).await;
        let payload = match server.get(&task_id).await {
            Ok((payload, next)) => {
                lost = 0;
                poll = next;
                payload
            }
            Err(TaskRequestError::Lost(_)) if lost < MAX_LOST_POLLS => {
                lost += 1;
                poll = (poll * 2).min(MAX_POLL);
                continue;
            }
            Err(error) => return Err(server.lost(error)),
        };
        match payload {
            TaskPayload::Working => {}
            TaskPayload::InputRequired { input_requests } => {
                let Some((input, key_prefix)) = input else {
                    return Err(InputCallError::InputUnsupported);
                };
                ask_person(input, key_prefix, &input_requests, &mut answers).await?;
                let open: HashSet<&String> = input_requests.keys().collect();
                let responses = answers
                    .iter()
                    .filter(|(key, _)| open.contains(key))
                    .map(|(key, answer)| (key.clone(), answer.clone()))
                    .collect();
                let update = ClientRequest::UpdateTaskRequest(UpdateTaskRequest::new(
                    UpdateTaskParams::new(&task_id, responses),
                ));
                match server.ask(update).await {
                    Ok(_) => {}
                    // Sent again with the next poll that still shows the key.
                    Err(TaskRequestError::Lost(_)) => {}
                    Err(error) => return Err(server.lost(error)),
                }
            }
            TaskPayload::Completed { result } => {
                guard.peer = None;
                return serde_json::from_value(Value::Object(result)).map_err(|error| {
                    server.lost(TaskRequestError::Refused(format!(
                        "its result is not a tool result: {error}"
                    )))
                });
            }
            TaskPayload::Failed { error } => {
                guard.peer = None;
                return Err(InputCallError::Capability(failed(upstream, error)));
            }
            TaskPayload::Cancelled => {
                guard.peer = None;
                return Err(InputCallError::Capability(CapabilityCallError::Cancelled {
                    message: format!("upstream `{upstream}` cancelled the task of this call"),
                }));
            }
            _ => {
                return Err(server.lost(TaskRequestError::Refused(
                    "its state is one that Labby does not know".to_owned(),
                )));
            }
        }
    }
}

fn failed(upstream: &str, error: rmcp::model::JsonObject) -> CapabilityCallError {
    match serde_json::from_value::<ErrorData>(Value::Object(error)) {
        Ok(data) => {
            let message = format!("upstream call failed: {data}");
            CapabilityCallError::from_service_error(ServiceError::McpError(data), message)
        }
        Err(_) => CapabilityCallError::Protocol {
            message: format!("the task of upstream `{upstream}` failed without a valid error"),
        },
    }
}

/// Ask the person what `requests` holds and `answers` does not.
async fn ask_person(
    input: &RunInput,
    key_prefix: &str,
    requests: &InputRequests,
    answers: &mut HashMap<String, Value>,
) -> Result<(), InputCallError> {
    let mut forwarded = CodeModeInputRequests::new();
    for (key, request) in requests {
        if answers.contains_key(key) {
            continue;
        }
        let request = serde_json::to_value(request).map_err(|error| {
            InputCallError::Capability(CapabilityCallError::Protocol {
                message: format!("upstream input request `{key}` could not be encoded: {error}"),
            })
        })?;
        forwarded.insert(format!("{key_prefix}.t.{key}"), request);
    }
    if forwarded.is_empty() {
        return Ok(());
    }
    let prefix = format!("{key_prefix}.t.");
    let given = input
        .request(forwarded)
        .await
        .map_err(InputCallError::Input)?;
    answers.extend(given.into_iter().filter_map(|(key, answer)| {
        key.strip_prefix(&prefix)
            .map(|key| (key.to_owned(), answer))
    }));
    Ok(())
}

/// What a server says about a task whose run is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeftTask {
    /// It still works on it, and wants to be asked again after this long.
    Working(Duration),
    /// It asks something that nobody can answer any more.
    Asks,
    /// It is done.
    Ended(CallEnd),
}

impl UpstreamPool {
    /// Ask the server of `config`, whose connection is ready, about a task
    /// that an ended process left with it. Reads only.
    pub(crate) async fn left_task(
        &self,
        config: &UpstreamConfig,
        oauth_subject: Option<&str>,
        task_id: &str,
    ) -> Result<LeftTask, String> {
        let peer = self.left_task_peer(config, oauth_subject).await?;
        let server = TaskServer {
            pool: self,
            upstream: &config.name,
            peer: &peer,
            meta: with_tasks_declaration(None),
        };
        let (payload, poll) = server
            .get(task_id)
            .await
            .map_err(TaskRequestError::into_message)?;
        Ok(match payload {
            TaskPayload::Working => LeftTask::Working(poll),
            TaskPayload::InputRequired { .. } => LeftTask::Asks,
            TaskPayload::Completed { result } => {
                // Only what the tool says: `_meta` may hold links to fetch files.
                let mut result = result;
                result.retain(|key, _| {
                    ["content", "structuredContent", "isError"].contains(&key.as_str())
                });
                let result = Value::Object(result);
                LeftTask::Ended(if result["isError"] == true {
                    CallEnd::Failed {
                        kind: "tool_error".to_owned(),
                        no_effects: false,
                        answered: true,
                    }
                } else {
                    CallEnd::Ok {
                        result: recorded_text(&result, RECORDED_RESULT_BYTES),
                        artifact: None,
                    }
                })
            }
            TaskPayload::Failed { .. } => LeftTask::Ended(CallEnd::Failed {
                kind: "upstream_error".to_owned(),
                no_effects: false,
                answered: false,
            }),
            TaskPayload::Cancelled => LeftTask::Ended(CallEnd::Failed {
                kind: "cancelled".to_owned(),
                no_effects: false,
                answered: false,
            }),
            _ => return Err("its state is one that Labby does not know".to_owned()),
        })
    }

    /// Tell the server of `config` to stop such a task.
    pub(crate) async fn cancel_left_task(
        &self,
        config: &UpstreamConfig,
        oauth_subject: Option<&str>,
        task_id: &str,
    ) -> Result<(), String> {
        let peer = self.left_task_peer(config, oauth_subject).await?;
        let server = TaskServer {
            pool: self,
            upstream: &config.name,
            peer: &peer,
            meta: with_tasks_declaration(None),
        };
        let request = ClientRequest::CancelTaskRequest(CancelTaskRequest::new(
            CancelTaskParams::new(task_id),
        ));
        server
            .ask(request)
            .await
            .map(drop)
            .map_err(TaskRequestError::into_message)
    }

    async fn left_task_peer(
        &self,
        config: &UpstreamConfig,
        oauth_subject: Option<&str>,
    ) -> Result<Peer<RoleClient>, String> {
        Ok(if config.oauth.is_some() {
            let subject = oauth_subject.ok_or("no sign-in for this server")?;
            self.acquire_or_connect_subject_guarded(config, subject)
                .await
                .map_err(|error| error.to_string())?
                .0
        } else {
            self.connections
                .read()
                .await
                .get(&config.name)
                .map(|connection| connection.peer.clone())
                .ok_or("the server is not connected")?
        })
    }
}

#[cfg(test)]
#[path = "code_mode_tasks_tests.rs"]
mod tests;
