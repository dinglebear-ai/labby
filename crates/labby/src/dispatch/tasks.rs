//! Authenticated, owner-scoped Agent Task surface shared by HTTP and MCP.

pub(crate) mod schedules;

use crate::{
    access::{
        AccessStoreError, ActionAuthoritySpec, AuthorityCeiling, AuthorityRequest,
        authorize_action, refresh_authority_epochs,
    },
    dispatch::{
        access_errors::map_store_error,
        agent_payloads::{AgentPayloadStore, inline_output},
        agents::{
            LiveExecutionAuthority, configured_task_executor, execution_safe_boundaries,
            map_agent_runtime_error, reject_server_assigned, request_safe_boundaries,
        },
        error::ToolError,
    },
};
use labby_auth::VerifiedIdentity;
use labby_primitives::{
    access::{
        ActionRef, Capability, InstallationId, OwnerScope, PrincipalId, ProjectId, ResourceFamily,
        ResourceId, ResourceRef, TeamId,
    },
    action::{ActionSpec, ParamSpec},
    agent::{AgentDefinition, AgentSessionBinding, AgentState},
    task::{TaskIntent, TaskSettlement, TaskState},
};
use labby_runtime::{
    agent_runtime::{
        AGENT_MAX_RUNTIME_MILLIS, AgentExecutionOutput, AgentExecutionRequest, AgentResourceBounds,
        AgentRuntimeError, Cancellation, system_now_millis,
    },
    authority::AuthoritySafeBoundary,
    task_runtime::{ScheduledTask, TaskLedger, TaskRuntimeError, TaskScheduler, execute_task},
};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

static TASK_SCHEDULER: LazyLock<TaskScheduler> =
    LazyLock::new(|| TaskScheduler::new(4).expect("valid fixed task quota"));
static TASK_CANCELLATIONS: LazyLock<Mutex<HashMap<String, (u32, Cancellation)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const TASK_MAX_RUNTIME_MILLIS: u64 = AGENT_MAX_RUNTIME_MILLIS;
const TASK_ATTEMPT_LEASE_MILLIS: u64 = TASK_MAX_RUNTIME_MILLIS;

const fn param(name: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        ty: "string",
        required: true,
        description: "",
    }
}
const fn optional_param(name: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        ty: "string",
        required: false,
        description: "",
    }
}
const fn action(
    name: &'static str,
    description: &'static str,
    params: &'static [ParamSpec],
) -> ActionSpec {
    ActionSpec {
        name,
        description,
        destructive: false,
        requires_admin: false,
        params,
        returns: "object",
        output_schema: None,
    }
}
pub const ACTIONS: &[ActionSpec] = &[
    action(
        "tasks.create",
        "Create an immutable Agent Task intent",
        &[
            param("task_id"),
            param("idempotency_key"),
            param("owner_kind"),
            param("owner_id"),
            param("agent_id"),
            param("input"),
            optional_param("input_digest"),
        ],
    ),
    action(
        "tasks.list",
        "List caller-visible Agent Tasks",
        &[optional_param("cursor"), optional_param("limit")],
    ),
    action(
        "tasks.get",
        "Get a caller-visible Agent Task",
        &[param("task_id")],
    ),
    action("tasks.queue", "Queue an Agent Task", &[param("task_id")]),
    action("tasks.cancel", "Cancel an Agent Task", &[param("task_id")]),
    action(
        "tasks.result",
        "Read an Agent Task result",
        &[param("task_id")],
    ),
    action(
        "tasks.schedule_create",
        "Create a durable recurring Task schedule",
        &[
            param("schedule_id"),
            param("name"),
            param("owner_kind"),
            param("owner_id"),
            param("agent_id"),
            param("input"),
            param("schedule"),
            optional_param("project_id"),
            optional_param("armed"),
            optional_param("retry_policy"),
        ],
    ),
    action(
        "tasks.schedule_list",
        "List caller-visible Task schedules",
        &[optional_param("cursor")],
    ),
    action(
        "tasks.schedule_get",
        "Get a Task schedule and its retained template",
        &[param("schedule_id")],
    ),
    action(
        "tasks.schedule_edit",
        "Edit a Task schedule's name, input, agent, cadence, or retry policy",
        &[
            param("schedule_id"),
            optional_param("name"),
            optional_param("agent_id"),
            optional_param("input"),
            optional_param("schedule"),
            optional_param("retry_policy"),
        ],
    ),
    action(
        "tasks.schedule_arm",
        "Arm a Task schedule",
        &[param("schedule_id")],
    ),
    action(
        "tasks.schedule_pause",
        "Pause a Task schedule",
        &[param("schedule_id")],
    ),
    action(
        "tasks.schedule_run_now",
        "Enqueue one immediate occurrence of a Task schedule",
        &[param("schedule_id"), param("idempotency_key")],
    ),
    action(
        "tasks.schedule_delete",
        "Delete a Task schedule and its schedule history",
        &[param("schedule_id")],
    ),
];

/// Exact capability the shared evaluator demands for `action`. The generated
/// action catalog and the surface admin gate derive from this table; no Task
/// action is platform-scoped, so none requires `lab:admin`.
pub(crate) fn required_capability(action: &str) -> Option<Capability> {
    Some(match action {
        "tasks.create" | "tasks.schedule_create" => Capability::ScopeCreate,
        "tasks.list"
        | "tasks.get"
        | "tasks.result"
        | "tasks.schedule_list"
        | "tasks.schedule_get" => Capability::ScopeRead,
        "tasks.queue"
        | "tasks.cancel"
        | "tasks.schedule_edit"
        | "tasks.schedule_arm"
        | "tasks.schedule_pause"
        | "tasks.schedule_run_now" => Capability::ScopeOperate,
        "tasks.schedule_delete" => Capability::ScopeDelete,
        _ => return None,
    })
}

#[derive(Clone)]
pub(crate) struct TaskDispatchContext {
    pub store: crate::access::AccessStore,
    pub identity: VerifiedIdentity,
    pub ceiling: AuthorityCeiling,
}

pub(crate) async fn dispatch(
    context: TaskDispatchContext,
    name: &str,
    params: Value,
) -> Result<Value, ToolError> {
    if name == "help" {
        return Ok(crate::dispatch::helpers::help_payload("tasks", ACTIONS));
    }
    if name == "schema" {
        return crate::dispatch::helpers::action_schema(ACTIONS, &required(&params, "action")?);
    }
    if !ACTIONS.iter().any(|a| a.name == name) {
        return Err(unknown(name));
    }
    if name.starts_with("tasks.schedule_") {
        return schedules::dispatch_schedule(context, name, params).await;
    }
    let now = now()?;
    match name {
        "tasks.create" => {
            reject_server_assigned(&params)?;
            let owner = owner(&params)?;
            let task_id = required(&params, "task_id")?;
            // Authorize before Agent lookup or raw-input materialization. The
            // transactional create below re-authorizes at commit, but this
            // preflight prevents denied callers from causing CAS writes.
            authorize(
                &context,
                name,
                &owner,
                task_id.clone(),
                Capability::ScopeCreate,
                now,
            )
            .await?;
            let request = authority_request(
                &context,
                name,
                &owner,
                task_id.clone(),
                Capability::ScopeCreate,
                now,
            )?;
            let agent = context
                .store
                .get_agent_definition(required(&params, "agent_id")?)
                .await
                .map_err(map)?
                .ok_or_else(denied)?;
            if agent.owner != owner || agent.state != AgentState::Active {
                return Err(denied());
            }
            let input_digest = materialize_task_input(&context.store, &params)?;
            let intent = TaskIntent {
                id: task_id.clone(),
                idempotency_key: required(&params, "idempotency_key")?,
                owner,
                project: params
                    .get("project_id")
                    .and_then(Value::as_str)
                    .map(|v| ProjectId::new(v.to_owned()).map_err(|_| invalid("project_id")))
                    .transpose()?,
                creator: PrincipalId::new("pending-authority-binding")
                    .map_err(|_| invalid("principal"))?,
                agent_id: agent.id,
                agent_version: agent.revision.version,
                agent_revision_digest: agent.revision.content_digest,
                input_digest,
                catalog_generation: agent.revision.catalog_generation,
                authority_fingerprint: context.identity.safe_fingerprint(),
            };
            // An identifier that is already taken must look exactly like an
            // authorization failure so `tasks.create` cannot be used as an
            // existence oracle across owners. The only exception is an exact
            // idempotent replay of the same intent, which the store still
            // re-authorizes before it returns the existing identifier.
            if let Some(existing) = context.store.get_agent_task(task_id).await.map_err(map)?
                && !is_idempotent_replay(&existing, &intent)
            {
                return Err(denied());
            }
            let id = context
                .store
                .authorize_and_create_agent_task(
                    request,
                    intent,
                    i64::try_from(now).map_err(|_| internal())?,
                )
                .await
                .map_err(map_create)?;
            Ok(json!({"task_id":id,"state":"created"}))
        }
        "tasks.list" => {
            let limit = page_limit(&params)?;
            let cursor = params
                .get("cursor")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let probe_owner = OwnerScope::Installation(
                InstallationId::new("authorized-list-probe").map_err(|_| internal())?,
            );
            let request = authority_request(
                &context,
                name,
                &probe_owner,
                "authorized-list-probe".to_owned(),
                Capability::ScopeRead,
                now,
            )?;
            let page = context
                .store
                .list_authorized_agent_tasks(cursor.to_owned(), limit, request)
                .await
                .map_err(map)?;
            let next_cursor = page.last().map(|record| record.intent.id.clone());
            let tasks = page.iter().map(render_summary).collect::<Vec<_>>();
            Ok(json!({"tasks":tasks,"next_cursor":next_cursor}))
        }
        "tasks.get" => {
            let record = load(&context, &params).await?;
            authorize(
                &context,
                name,
                &record.intent.owner,
                record.intent.id.clone(),
                Capability::ScopeRead,
                now,
            )
            .await?;
            Ok(render_summary(&record))
        }
        "tasks.result" => {
            let record = load(&context, &params).await?;
            let authority_lease = authorize(
                &context,
                name,
                &record.intent.owner,
                record.intent.id.clone(),
                Capability::ScopeRead,
                now,
            )
            .await?;
            // Task outputs default to creator-only. Team administration is
            // not a secret-output grant; a future broader policy must be
            // captured explicitly in the durable intent.
            if !record.state.terminal()
                || record.intent.creator.as_str() != authority_lease.binding().principal_id()
            {
                return Err(denied());
            }
            let mut result = render_result(&record);
            if let Some(digest) = record.output_digest.as_deref() {
                // A recorded digest whose bytes are missing, oversized, or no
                // longer verify is an error with its own stable kind; the
                // caller must never receive a digest with silently absent text.
                let output =
                    AgentPayloadStore::for_access_store(&context.store).load_output(digest)?;
                let (inline, truncated) = inline_output(output);
                result["output"] = Value::String(inline);
                result["output_truncated"] = Value::Bool(truncated);
            }
            Ok(result)
        }
        "tasks.queue" => {
            let record = load(&context, &params).await?;
            queue_authorized_task(context, record, None, now).await
        }
        "tasks.cancel" => {
            let record = load(&context, &params).await?;
            let request = authority_request(
                &context,
                name,
                &record.intent.owner,
                record.intent.id.clone(),
                Capability::ScopeOperate,
                now,
            )?;
            let task_id = record.intent.id.clone();
            let transition_now = i64::try_from(now).map_err(|_| internal())?;
            let response_state = {
                // The transition and same-process live-token signal must have
                // the same owned lifetime. Otherwise the durable Cancelling row
                // can commit after a dropped request without the executor ever
                // observing the cancellation request.
                let owned_context = context.clone();
                let owned_record = record.clone();
                tokio::spawn(async move {
                    owned_context
                        .store
                        .authorize_and_transition_agent_task(
                            request,
                            task_id.clone(),
                            owned_record.state,
                            TaskState::Cancelling,
                            owned_context.identity.safe_fingerprint(),
                            owned_record.attempt,
                            transition_now,
                            None,
                        )
                        .await
                        .map_err(map)?;
                    let live_owner = signal_task_cancellation(&task_id);
                    if owned_record.state == TaskState::Running && live_owner {
                        Ok::<_, ToolError>("cancelling")
                    } else {
                        owned_context
                            .store
                            .transition_agent_task(
                                task_id,
                                TaskState::Cancelling,
                                TaskState::Cancelled,
                                owned_context.identity.safe_fingerprint(),
                                owned_record.attempt,
                                transition_now,
                            )
                            .await
                            .map_err(map)?;
                        Ok("cancelled")
                    }
                })
                .await
                .map_err(|_| internal())??
            };
            Ok(json!({"task_id":record.intent.id,"state":response_state}))
        }
        _ => Err(unknown(name)),
    }
}

/// Move a Task from `created` (or resume an ownerless `queued` row) into the
/// fenced execution path. `schedule_admission` carries the scheduler's claim
/// fence for occurrences it admits; the store refuses to queue a scheduled
/// Task without it and refuses a fence that no longer matches the schedule.
pub(crate) async fn queue_authorized_task(
    context: TaskDispatchContext,
    record: crate::access::TaskRecord,
    schedule_admission: Option<crate::access::task_schedule::ScheduleAdmission>,
    now: u64,
) -> Result<Value, ToolError> {
    // Refuse to move a Task out of `created` when its pinned Agent revision
    // has already drifted; the authoritative re-check happens again inside
    // `execute_queued` before the lease.
    pinned_definition(&context, &record).await?;
    let request = authority_request(
        &context,
        "tasks.queue",
        &record.intent.owner,
        record.intent.id.clone(),
        Capability::ScopeOperate,
        now,
    )?;
    let task_id = record.intent.id.clone();
    let transition_now = i64::try_from(now).map_err(|_| internal())?;
    // Own the durable queue transition before awaiting it from the request.
    // AccessStore work may commit on its blocking worker even when this
    // request future is dropped; keeping the transition, cancellation
    // registration, and execution handoff in one spawned owner closes that
    // post-commit abandonment gap.
    let attempt = record.attempt.saturating_add(1);
    let owned_context = context.clone();
    let owned_record = record.clone();
    tokio::spawn(async move {
        let authority_lease = match owned_record.state {
            TaskState::Created => owned_context
                .store
                .authorize_and_transition_agent_task(
                    request,
                    task_id.clone(),
                    TaskState::Created,
                    TaskState::Queued,
                    owned_context.identity.safe_fingerprint(),
                    owned_record.attempt,
                    transition_now,
                    schedule_admission,
                )
                .await
                .map_err(map)?,
            TaskState::Queued => {
                let lease = authorize_action(&owned_context.store, request)
                    .await
                    .map_err(map)?;
                // A queued row with an in-process owner is already
                // being handed to the scheduler. A queued row with
                // no owner is a crash/restart handoff gap and may be
                // safely resumed by this freshly authorized caller.
                if task_has_live_owner(&task_id) {
                    return Ok::<(), ToolError>(());
                }
                lease
            }
            _ => return Err(denied()),
        };
        let cancellation = Cancellation::new();
        register_task_cancellation(task_id.clone(), attempt, cancellation.clone());
        let execution_context = owned_context.clone();
        let execution_record = owned_record.clone();
        tokio::spawn(async move {
            let result = execute_queued(
                &execution_context,
                &execution_record,
                authority_lease,
                cancellation,
                now,
            )
            .await;
            unregister_task_cancellation(&task_id, attempt);
            if let Err(error) = result {
                tracing::warn!(
                    task_id = %task_id,
                    kind = error.kind(),
                    "detached Agent Task attempt did not complete normally"
                );
                // A failure before lease acquisition otherwise leaves
                // a durable queued row with no owner. Expire only when
                // this attempt still owns the queued state; concurrent
                // cancellation or execution wins through the state fence.
                if let Ok(Some(current)) = execution_context
                    .store
                    .get_agent_task(task_id.clone())
                    .await
                    && current.state == TaskState::Queued
                {
                    drop(
                        execution_context
                            .store
                            .transition_agent_task(
                                task_id,
                                TaskState::Queued,
                                TaskState::Expired,
                                execution_context.identity.safe_fingerprint(),
                                current.attempt,
                                i64::try_from(system_now_millis()).unwrap_or(i64::MAX),
                            )
                            .await,
                    );
                }
            }
        });
        Ok::<(), ToolError>(())
    })
    .await
    .map_err(|_| internal())??;
    Ok(json!({"task_id":record.intent.id,"state":"queued"}))
}

/// Materialize the caller's raw `input` in the Task-input CAS namespace. An
/// optional `input_digest` is verification only: it must match the digest of
/// the supplied bytes and never substitutes for them.
fn materialize_task_input(
    store: &crate::access::AccessStore,
    params: &Value,
) -> Result<String, ToolError> {
    let input = required(params, "input")?;
    AgentPayloadStore::for_access_store(store)
        .store_task_input(&input, params.get("input_digest").and_then(Value::as_str))
}

async fn load(
    context: &TaskDispatchContext,
    params: &Value,
) -> Result<crate::access::TaskRecord, ToolError> {
    context
        .store
        .get_agent_task(required(params, "task_id")?)
        .await
        .map_err(map)?
        .ok_or_else(denied)
}
async fn authorize(
    context: &TaskDispatchContext,
    name: &str,
    owner: &OwnerScope,
    id: String,
    capability: Capability,
    now: u64,
) -> Result<labby_runtime::authority::AuthorityLease, ToolError> {
    authorize_action(
        &context.store,
        authority_request(context, name, owner, id, capability, now)?,
    )
    .await
    .map_err(map)
}
fn authority_request(
    context: &TaskDispatchContext,
    name: &str,
    owner: &OwnerScope,
    id: String,
    capability: Capability,
    now: u64,
) -> Result<AuthorityRequest, ToolError> {
    let action = ActionRef::new("tasks", name).map_err(|_| invalid("action"))?;
    // The queue lease is carried into the fenced attempt and rechecked at its
    // safe boundaries, so it must cover the whole runtime bound.
    let spec = ActionAuthoritySpec::new(action.clone(), ResourceFamily::Task, capability);
    let (spec, safe_boundaries) = if name == "tasks.queue" {
        (
            spec.with_lease_lifetime_millis(TASK_MAX_RUNTIME_MILLIS),
            execution_safe_boundaries(),
        )
    } else {
        (spec, request_safe_boundaries())
    };
    Ok(AuthorityRequest::new(
        context.identity.clone(),
        ActionAuthoritySpec::SCHEMA_VERSION,
        action.clone(),
        ResourceRef::new(
            owner.clone(),
            ResourceFamily::Task,
            ResourceId::new(id).map_err(|_| invalid("task_id"))?,
        ),
        context.ceiling.clone(),
        None,
        now,
        safe_boundaries,
        vec![spec],
    ))
}

/// Load the Agent definition a Task intent was pinned to and refuse to hand it
/// out when the live definition no longer matches the pinned revision
/// (version or content digest) or is no longer active. The denial is the
/// shared non-enumerating error so the caller cannot learn which part drifted.
async fn pinned_definition(
    context: &TaskDispatchContext,
    record: &crate::access::TaskRecord,
) -> Result<AgentDefinition, ToolError> {
    let definition = context
        .store
        .get_agent_definition(record.intent.agent_id.clone())
        .await
        .map_err(map)?
        .ok_or_else(denied)?;
    if !pinned_revision_matches(&definition, &record.intent) {
        return Err(denied());
    }
    Ok(definition)
}
fn pinned_revision_matches(definition: &AgentDefinition, intent: &TaskIntent) -> bool {
    definition.state == AgentState::Active
        && definition.owner == intent.owner
        && definition.revision.version == intent.agent_version
        && definition.revision.content_digest == intent.agent_revision_digest
}
/// An exact replay of caller-controlled immutable intent fields may pass the
/// early identifier check. The store performs the final full-intent comparison
/// after authorization has replaced the placeholder creator with the resolved
/// principal. Anything else that reuses the identifier is treated as taken.
fn is_idempotent_replay(existing: &crate::access::TaskRecord, intent: &TaskIntent) -> bool {
    existing.intent.id == intent.id
        && existing.intent.idempotency_key == intent.idempotency_key
        && existing.intent.owner == intent.owner
        && existing.intent.project == intent.project
        && existing.intent.agent_id == intent.agent_id
        && existing.intent.agent_version == intent.agent_version
        && existing.intent.agent_revision_digest == intent.agent_revision_digest
        && existing.intent.input_digest == intent.input_digest
        && existing.intent.catalog_generation == intent.catalog_generation
        && existing.intent.authority_fingerprint == intent.authority_fingerprint
}

fn register_task_cancellation(task_id: String, attempt: u32, cancellation: Cancellation) {
    TASK_CANCELLATIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(task_id, (attempt, cancellation));
}

fn task_has_live_owner(task_id: &str) -> bool {
    TASK_CANCELLATIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(task_id)
}

fn signal_task_cancellation(task_id: &str) -> bool {
    if let Some((_attempt, cancellation)) = TASK_CANCELLATIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(task_id)
        .cloned()
    {
        cancellation.cancel();
        true
    } else {
        false
    }
}

fn unregister_task_cancellation(task_id: &str, attempt: u32) {
    let mut cancellations = TASK_CANCELLATIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cancellations
        .get(task_id)
        .is_some_and(|(registered, _)| *registered == attempt)
    {
        cancellations.remove(task_id);
    }
}

async fn execute_queued(
    context: &TaskDispatchContext,
    record: &crate::access::TaskRecord,
    lease: labby_runtime::authority::AuthorityLease,
    cancellation: Cancellation,
    now: u64,
) -> Result<(), ToolError> {
    use sha2::{Digest as _, Sha256};
    // Revalidate the pinned Agent revision at execution time, before any lease
    // is acquired or an executor is admitted.
    let definition = pinned_definition(context, record).await?;
    let epochs = refresh_authority_epochs(
        &context.store,
        context.identity.clone(),
        record.intent.owner.clone(),
        Capability::ScopeOperate,
    )
    .await
    .map_err(map)?;
    // Durable transition and execution are separate boundaries: the lease
    // must still be current against freshly read epochs before any executor
    // is admitted.
    lease
        .validate_at(AuthoritySafeBoundary::BeforeCommit, now, &epochs)
        .map_err(|_| map_agent_runtime_error(&AgentRuntimeError::Revoked))?;
    let attempt = record.attempt.saturating_add(1);
    let fence = hex::encode(Sha256::digest(format!(
        "{}:{attempt}:{now}",
        record.intent.id
    )));
    // Task runtime requires the durable fence to be bounded by the Agent
    // runtime itself; a longer lease would leave a live fence after the
    // executor has already been abandoned.
    let expires = now.saturating_add(TASK_ATTEMPT_LEASE_MILLIS);
    let request = AgentExecutionRequest {
        definition: definition.clone(),
        session: AgentSessionBinding {
            session_id: format!("task-{}-{attempt}", record.intent.id),
            agent_id: definition.id.clone(),
            agent_version: definition.revision.version,
            // The runtime rejects a session whose principal or epoch fingerprint
            // differs from the lease binding; both come from the lease itself.
            principal: PrincipalId::new(lease.binding().principal_id())
                .map_err(|_| invalid("principal"))?,
            owner: record.intent.owner.clone(),
            catalog_generation: definition.revision.catalog_generation.clone(),
            authority_fingerprint: lease.epoch_fingerprint().as_str().into(),
            lease_expires_at: i64::try_from(lease.expires_at_millis()).map_err(|_| internal())?,
        },
        lease,
        bounds: AgentResourceBounds {
            max_runtime_millis: TASK_MAX_RUNTIME_MILLIS,
            max_output_bytes: 16 * 1024 * 1024,
            max_external_effects: 1_000,
        },
    };
    let task = ScheduledTask {
        task_id: record.intent.id.clone(),
        owner: record.intent.owner.clone(),
        attempt,
        fencing_token: fence,
        lease_expires_at: expires,
        agent_request: request,
    };
    let ledger = StoreLedger {
        store: context.store.clone(),
        actor: context.identity.safe_fingerprint(),
    };
    let _ = ledger.recover_expired(now).await.map_err(|_| internal())?;
    let executor = configured_task_executor(&context.store, &record.intent.input_digest);
    let attribution = labby_runtime::usage_actor::UsageAttribution {
        // Task telemetry is attributed by trusted agent/task/harness identities below.
        // Do not derive a user pseudonym from the durable creator principal here.
        inbound_actor: None,
        actor_kind: Some("agent".into()),
        surface: Some("task".into()),
        agent_id: Some(definition.id.to_string()),
        task_id: Some(record.intent.id.to_string()),
        harness_id: Some(definition.revision.harness_digest.clone()),
        // Agent Tasks execute inside the gateway process.
        network_origin: Some("local".into()),
        ..Default::default()
    };
    labby_runtime::usage_actor::scope_attributed(
        attribution,
        execute_task(
            &TASK_SCHEDULER,
            &ledger,
            &LiveExecutionAuthority {
                store: context.store.clone(),
                identity: context.identity.clone(),
                owner: record.intent.owner.clone(),
                definition,
            },
            &executor,
            task,
            cancellation,
            now,
        ),
    )
    .await
    .map(drop)
    .map_err(|error| map_task_runtime_error(&record.intent.id, &error))
}

struct StoreLedger {
    store: crate::access::AccessStore,
    actor: String,
}
impl TaskLedger for StoreLedger {
    async fn acquire(&self, task: &ScheduledTask) -> Result<(), TaskRuntimeError> {
        let current = system_now_millis();
        if task.lease_expires_at <= current {
            return Err(TaskRuntimeError::InvalidLease);
        }
        let now = i64::try_from(current).map_err(|_| TaskRuntimeError::Unavailable)?;
        self.store
            .acquire_agent_task_lease(
                task.task_id.clone(),
                task.attempt,
                task.fencing_token.clone(),
                i64::try_from(task.lease_expires_at).map_err(|_| TaskRuntimeError::Unavailable)?,
                now,
            )
            .await
            .map_err(|_| TaskRuntimeError::FencedConflict)?;
        self.store
            .settle_agent_task(
                task.task_id.clone(),
                TaskState::Queued,
                TaskState::Running,
                self.actor.clone(),
                task.attempt,
                task.fencing_token.clone(),
                TaskSettlement {
                    state: TaskState::Running,
                    output_digest: None,
                    error_code: None,
                    settled_at: now,
                },
                now,
            )
            .await
            .map_err(|_| TaskRuntimeError::FencedConflict)
    }
    async fn settle(
        &self,
        task: &ScheduledTask,
        state: TaskState,
        output: Option<&AgentExecutionOutput>,
        reason: Option<&str>,
    ) -> Result<(), TaskRuntimeError> {
        let current = system_now_millis();
        let now = i64::try_from(current).map_err(|_| TaskRuntimeError::Unavailable)?;
        if task.lease_expires_at <= current {
            // Expire the durable owner before refusing settlement. This makes
            // lease expiry an actual fence rather than a recovery hint.
            self.store
                .recover_expired_agent_tasks(now)
                .await
                .map_err(|_| TaskRuntimeError::Unavailable)?;
            return Err(TaskRuntimeError::FencedConflict);
        }
        let from = if state == TaskState::Cancelled {
            TaskState::Cancelling
        } else {
            TaskState::Running
        };
        self.store
            .settle_agent_task(
                task.task_id.clone(),
                from,
                state,
                self.actor.clone(),
                task.attempt,
                task.fencing_token.clone(),
                TaskSettlement {
                    state,
                    output_digest: output.map(|v| v.digest.clone()),
                    error_code: reason.map(str::to_owned),
                    settled_at: now,
                },
                now,
            )
            .await
            .map_err(|_| TaskRuntimeError::FencedConflict)
    }
    async fn recover_expired(&self, now: u64) -> Result<usize, TaskRuntimeError> {
        self.store
            .recover_expired_agent_tasks(
                i64::try_from(now).map_err(|_| TaskRuntimeError::Unavailable)?,
            )
            .await
            .map_err(|_| TaskRuntimeError::Unavailable)
    }
}
/// Parse the owner scope for a caller-created Task. `installation` is not a
/// valid Task owner per the authority matrix, so it is rejected as invalid
/// input rather than being authorized against platform-administrator authority.
fn owner(params: &Value) -> Result<OwnerScope, ToolError> {
    let id = required(params, "owner_id")?;
    match required(params, "owner_kind")?.as_str() {
        "team" => Ok(OwnerScope::Team(
            TeamId::new(id).map_err(|_| invalid("owner_id"))?,
        )),
        "project" => Ok(OwnerScope::Project(
            ProjectId::new(id).map_err(|_| invalid("owner_id"))?,
        )),
        "personal" => Ok(OwnerScope::Personal(
            PrincipalId::new(id).map_err(|_| invalid("owner_id"))?,
        )),
        _ => Err(invalid("owner_kind")),
    }
}
fn owner_wire(owner: &OwnerScope) -> (&'static str, &str) {
    match owner {
        OwnerScope::Installation(x) => ("installation", x.as_str()),
        OwnerScope::Team(x) => ("team", x.as_str()),
        OwnerScope::Project(x) => ("project", x.as_str()),
        OwnerScope::Personal(x) => ("personal", x.as_str()),
    }
}
/// Caller-visible Task summary. Deliberately omits `output_digest` and
/// `error_code`: those are result material and are only released through
/// `tasks.result` to the Task creator once the Task is terminal.
fn render_summary(v: &crate::access::TaskRecord) -> Value {
    let (kind, id) = owner_wire(&v.intent.owner);
    json!({"task_id":v.intent.id,"owner_kind":kind,"owner_id":id,"agent_id":v.intent.agent_id,"agent_version":v.intent.agent_version,"state":v.state.wire(),"attempt":v.attempt,"created_at":v.created_at,"updated_at":v.updated_at})
}
/// Full Task result. Only `tasks.result` may render this, and only for the
/// creator of a terminal Task.
fn render_result(v: &crate::access::TaskRecord) -> Value {
    let mut value = render_summary(v);
    value["output_digest"] = json!(v.output_digest);
    value["error_code"] = json!(v.error_code);
    value
}
fn required(v: &Value, k: &str) -> Result<String, ToolError> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| invalid(k))
}
fn page_limit(params: &Value) -> Result<usize, ToolError> {
    match params.get("limit") {
        None | Some(Value::Null) => Ok(100),
        Some(Value::String(value)) => value
            .parse::<usize>()
            .ok()
            .filter(|value| (1..=100).contains(value))
            .ok_or_else(|| invalid("limit")),
        _ => Err(invalid("limit")),
    }
}
fn now() -> Result<u64, ToolError> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| internal())?
            .as_millis(),
    )
    .map_err(|_| internal())
}
fn invalid(p: &str) -> ToolError {
    ToolError::InvalidParam {
        message: format!("invalid parameter `{p}`"),
        param: p.into(),
    }
}
fn denied() -> ToolError {
    ToolError::Forbidden {
        message: "access denied".into(),
        required_scopes: vec![],
    }
}
fn internal() -> ToolError {
    ToolError::internal_message("Task service unavailable")
}
fn map(error: AccessStoreError) -> ToolError {
    map_store_error("tasks", error, denied)
}
/// Map a Task create failure. A reused identifier that reaches the store is an
/// authorization-shaped outcome for the caller and must not become an
/// enumerable outage:
///
/// - the store reports a reused `idempotency_key` with different intent
///   content as a `task_idempotency` integrity violation;
/// - a lost race on the `task_id` primary key is reported by the store as the
///   typed `task_id` integrity violation (`access::task::map_task_insert_error`).
/// A taken Task identifier must be indistinguishable from a denial, so an
/// existing row never becomes an existence oracle for a caller who cannot see
/// it. The store maps raced SQLite uniqueness failures to typed integrity
/// violations before they reach dispatch, so this layer never matches database
/// error text.
fn map_create(error: AccessStoreError) -> ToolError {
    match error {
        AccessStoreError::IntegrityViolation {
            check: "task_idempotency" | "task_id",
        } => denied(),
        other => map(other),
    }
}
/// Map a typed Task runtime failure to the shared error envelope without
/// losing the reason. Agent-runtime causes reuse the Agent mapping so both
/// surfaces agree on `authority_changed`, `source_unavailable`,
/// `quota_exceeded`, `cancelled`, and `service_unavailable`.
fn map_task_runtime_error(task_id: &str, error: &TaskRuntimeError) -> ToolError {
    match error {
        TaskRuntimeError::Agent(inner) => map_agent_runtime_error(inner),
        TaskRuntimeError::FencedConflict => ToolError::Conflict {
            message: "Agent Task attempt was fenced by a newer lease or settlement".into(),
            existing_id: task_id.to_owned(),
        },
        TaskRuntimeError::Unavailable => ToolError::Sdk {
            sdk_kind: "service_unavailable".into(),
            message: "Agent Task runtime is unavailable".into(),
        },
        TaskRuntimeError::Saturated => ToolError::Sdk {
            sdk_kind: "queue_saturated".into(),
            message: "this owner already has its quota of live Agent Task attempts".into(),
        },
        TaskRuntimeError::InvalidLease | TaskRuntimeError::InvalidQuota => {
            ToolError::internal_message("Agent Task execution request is invalid")
        }
    }
}
fn unknown(name: &str) -> ToolError {
    ToolError::UnknownAction {
        message: "unknown Task action".into(),
        valid: ACTIONS.iter().map(|a| a.name.into()).collect(),
        hint: ACTIONS
            .iter()
            .find(|a| a.name.starts_with(name))
            .map(|a| a.name.into()),
    }
}
pub async fn dispatch_unbound(name: &str, params: Value) -> Result<Value, ToolError> {
    if name == "help" {
        return Ok(crate::dispatch::helpers::help_payload("tasks", ACTIONS));
    }
    if name == "schema" {
        return crate::dispatch::helpers::action_schema(ACTIONS, &required(&params, "action")?);
    }
    Err(denied())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{AccessStore, AddTeamMemberInput, TeamRole};
    use crate::dispatch::agents::{
        self,
        test_support::{
            BOOTSTRAP_PRINCIPAL, agent_context, agent_params, browser, digest, fixture,
        },
    };
    use labby_runtime::{agent_runtime::AgentRuntimeError, authority::AuthorityLeaseError};

    /// Team the bootstrap flow creates with the bootstrap owner as its owner.
    const BOOTSTRAP_TEAM: &str = "bootstrap-initial-team";
    /// Second principal linked to `browser("member-subject")`.
    const MEMBER_PRINCIPAL: &str = "member-1";

    fn envelope(error: &ToolError) -> Value {
        serde_json::from_str(&error.to_string()).unwrap()
    }
    fn task_context(store: &AccessStore, identity: &VerifiedIdentity) -> TaskDispatchContext {
        TaskDispatchContext {
            store: store.clone(),
            identity: identity.clone(),
            ceiling: AuthorityCeiling::trusted_local(),
        }
    }
    const TASK_INPUT: &str = "hello";
    fn task_params(task_id: &str, agent_id: &str) -> Value {
        json!({
            "task_id": task_id,
            "idempotency_key": format!("{task_id}-key"),
            "owner_kind": "personal",
            "owner_id": BOOTSTRAP_PRINCIPAL,
            "agent_id": agent_id,
            "input": TASK_INPUT,
        })
    }
    fn task_input_digest() -> String {
        labby_primitives::digest::Sha256Digest::of(TASK_INPUT.as_bytes()).to_string()
    }
    async fn wait_for_task_terminal(
        store: &AccessStore,
        task_id: &str,
    ) -> crate::access::TaskRecord {
        for _ in 0..200 {
            let record = store
                .get_agent_task(task_id.to_owned())
                .await
                .unwrap()
                .expect("task exists");
            if record.state.terminal() {
                return record;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("task `{task_id}` did not settle within five seconds");
    }

    async fn create_agent(store: &AccessStore, owner: &VerifiedIdentity, agent_id: &str) {
        agents::dispatch(
            agent_context(store, owner),
            "agents.create",
            agent_params(agent_id),
        )
        .await
        .unwrap();
    }
    /// Add a second principal to the bootstrap team as a team admin (not the
    /// creator of anything) and return its identity.
    async fn add_team_admin(store: &AccessStore, owner: &VerifiedIdentity) -> VerifiedIdentity {
        store
            .execute_test_statement(
                "INSERT INTO principals VALUES('member-1','bootstrap-local','user','active','Member',10,10);
                 INSERT INTO principal_links VALUES('member-link','member-1','external','https://accounts.google.com','member-subject',NULL,'active',1,1,10,10);",
            )
            .await
            .unwrap();
        store
            .add_team_member(
                AddTeamMemberInput::new(
                    owner.clone(),
                    BOOTSTRAP_TEAM,
                    MEMBER_PRINCIPAL,
                    TeamRole::Admin,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        browser("member-subject")
    }
    fn assert_summary_shape(value: &Value) {
        let object = value.as_object().unwrap();
        assert!(!object.contains_key("output_digest"), "{value}");
        assert!(!object.contains_key("error_code"), "{value}");
        for key in [
            "task_id",
            "owner_kind",
            "owner_id",
            "agent_id",
            "agent_version",
            "state",
            "attempt",
            "created_at",
            "updated_at",
        ] {
            assert!(object.contains_key(key), "missing {key}: {value}");
        }
    }

    #[test]
    fn every_action_has_a_capability_and_none_is_platform_scoped() {
        for spec in ACTIONS {
            let capability = required_capability(spec.name);
            assert!(capability.is_some(), "{}", spec.name);
            assert_eq!(
                spec.requires_admin,
                capability.is_some_and(Capability::is_platform),
                "{}",
                spec.name
            );
        }
        assert_eq!(required_capability("tasks.bogus"), None);
    }

    #[test]
    fn catalog_is_complete() {
        // Six durable Task actions plus the eight `tasks.schedule_*` actions.
        assert_eq!(ACTIONS.len(), 14);
        assert!(ACTIONS.iter().all(|a| a.name.starts_with("tasks.")));
        let create = ACTIONS
            .iter()
            .find(|action| action.name == "tasks.create")
            .unwrap();
        assert!(
            create
                .params
                .iter()
                .any(|param| param.name == "input_digest" && !param.required)
        );
        assert!(
            create
                .params
                .iter()
                .any(|param| param.name == "input" && param.required)
        );
    }

    /// A non-string `input` is reported against `input`, never as a
    /// misleading complaint about an unrelated parameter.
    #[tokio::test]
    async fn create_rejects_non_string_input() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let context = task_context(&store, &owner);
        for input in [json!(42), json!(["a"]), json!({"text":"a"}), json!(null)] {
            let mut params = task_params("typed-task", "agent-1");
            params["input"] = input.clone();
            let error = dispatch(context.clone(), "tasks.create", params)
                .await
                .unwrap_err();
            assert_eq!(error.kind(), "invalid_param", "{input}");
            assert_eq!(envelope(&error)["param"], "input", "{input}");
        }
        assert!(
            store
                .get_agent_task("typed-task".into())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn input_digest_is_verification_only() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let context = task_context(&store, &owner);
        // A digest without the bytes it names cannot create a Task.
        let mut digest_only = task_params("digest-only", "agent-1");
        digest_only.as_object_mut().unwrap().remove("input");
        digest_only["input_digest"] = json!(task_input_digest());
        let error = dispatch(context.clone(), "tasks.create", digest_only)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_param");
        assert_eq!(envelope(&error)["param"], "input");
        // A mismatching digest is rejected; a matching one is accepted.
        let mut mismatched = task_params("mismatched", "agent-1");
        mismatched["input_digest"] = json!(digest('2'));
        let error = dispatch(context.clone(), "tasks.create", mismatched)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_param");
        assert_eq!(envelope(&error)["param"], "input_digest");
        let mut verified = task_params("verified", "agent-1");
        verified["input_digest"] = json!(task_input_digest());
        dispatch(context, "tasks.create", verified).await.unwrap();
    }
    #[tokio::test]
    async fn unbound_is_non_enumerating() {
        assert_eq!(
            dispatch_unbound("tasks.get", json!({"task_id":"guessed"}))
                .await
                .unwrap_err()
                .kind(),
            "forbidden"
        );
    }

    // B-C2: summary renderers never carry result material.
    #[test]
    fn summary_render_omits_result_material_and_result_render_includes_it() {
        let record = crate::access::TaskRecord {
            intent: TaskIntent {
                id: "t-1".into(),
                idempotency_key: "k-1".into(),
                owner: OwnerScope::Personal(PrincipalId::new(BOOTSTRAP_PRINCIPAL).unwrap()),
                project: None,
                creator: PrincipalId::new(BOOTSTRAP_PRINCIPAL).unwrap(),
                agent_id: "a-1".into(),
                agent_version: 1,
                agent_revision_digest: digest('a'),
                input_digest: digest('1'),
                catalog_generation: "catalog-1".into(),
                authority_fingerprint: "fp".into(),
            },
            state: TaskState::Succeeded,
            attempt: 1,
            output_digest: Some(digest('9')),
            error_code: Some("secret-reason".into()),
            created_at: 10,
            updated_at: 20,
        };
        let summary = render_summary(&record);
        assert_summary_shape(&summary);
        assert_eq!(summary["created_at"], 10);
        assert_eq!(summary["updated_at"], 20);
        assert!(!summary.to_string().contains("secret-reason"));
        assert!(!summary.to_string().contains(&digest('9')));
        let result = render_result(&record);
        assert_eq!(result["output_digest"], digest('9'));
        assert_eq!(result["error_code"], "secret-reason");
        assert_eq!(result["state"], "succeeded");
    }

    // B-C2: a team admin who did not create the Task sees the summary through
    // `tasks.get`/`tasks.list` and is denied by `tasks.result`; the creator
    // receives the full result only once the Task is terminal.
    #[tokio::test]
    async fn team_bound_authority_filters_task_actions_and_pages() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "personal-agent").await;
        let mut context = task_context(&store, &owner);
        dispatch(
            context.clone(),
            "tasks.create",
            task_params("personal-task", "personal-agent"),
        )
        .await
        .unwrap();
        context.ceiling.bound_team = Some(BOOTSTRAP_TEAM.to_owned());
        let listed = dispatch(context.clone(), "tasks.list", json!({}))
            .await
            .unwrap();
        assert_eq!(listed["tasks"], json!([]));
        assert!(listed["next_cursor"].is_null());
        assert_eq!(
            dispatch(context, "tasks.get", json!({"task_id":"personal-task"}))
                .await
                .unwrap_err()
                .kind(),
            "forbidden"
        );
    }

    #[tokio::test]
    async fn result_material_is_creator_only_and_terminal_only() {
        let (_dir, store, owner) = fixture().await;
        let admin = add_team_admin(&store, &owner).await;
        let mut agent = agent_params("team-agent");
        agent["owner_kind"] = json!("team");
        agent["owner_id"] = json!(BOOTSTRAP_TEAM);
        agents::dispatch(agent_context(&store, &owner), "agents.create", agent)
            .await
            .unwrap();
        let mut task = task_params("team-task", "team-agent");
        task["owner_kind"] = json!("team");
        task["owner_id"] = json!(BOOTSTRAP_TEAM);
        let created = dispatch(task_context(&store, &owner), "tasks.create", task)
            .await
            .unwrap();
        assert_eq!(created["task_id"], "team-task");
        let stored = store
            .get_agent_task("team-task".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.intent.creator.as_str(), BOOTSTRAP_PRINCIPAL);

        // The admin can read the summary but never the result.
        let admin_context = task_context(&store, &admin);
        let got = dispatch(
            admin_context.clone(),
            "tasks.get",
            json!({"task_id":"team-task"}),
        )
        .await
        .unwrap();
        assert_summary_shape(&got);
        assert_eq!(got["state"], "created");
        let listed = dispatch(admin_context.clone(), "tasks.list", json!({}))
            .await
            .unwrap();
        let listed = listed["tasks"].as_array().unwrap();
        assert_eq!(listed.len(), 1);
        assert_summary_shape(&listed[0]);
        let admin_denied = dispatch(
            admin_context.clone(),
            "tasks.result",
            json!({"task_id":"team-task"}),
        )
        .await
        .unwrap_err();
        assert_eq!(admin_denied.kind(), "forbidden");
        assert_eq!(envelope(&admin_denied)["message"], "access denied");

        // The creator is denied while the Task is not terminal.
        let owner_context = task_context(&store, &owner);
        let early = dispatch(
            owner_context.clone(),
            "tasks.result",
            json!({"task_id":"team-task"}),
        )
        .await
        .unwrap_err();
        assert_eq!(early.kind(), "forbidden");

        // Queueing is durable and service-owned: the call returns as soon as
        // the Task is queued, while the detached attempt owns execution and
        // terminal settlement even if the request future is dropped.
        let queued = dispatch(
            owner_context.clone(),
            "tasks.queue",
            json!({"task_id":"team-task"}),
        )
        .await
        .unwrap();
        assert_eq!(queued["state"], "queued");
        let settled = wait_for_task_terminal(&store, "team-task").await;
        assert!(settled.state.terminal(), "{:?}", settled.state);

        let result = dispatch(
            owner_context.clone(),
            "tasks.result",
            json!({"task_id":"team-task"}),
        )
        .await
        .unwrap();
        let object = result.as_object().unwrap();
        assert!(object.contains_key("output_digest"), "{result}");
        assert!(object.contains_key("error_code"), "{result}");
        if settled.state == TaskState::Failed {
            assert_eq!(result["error_code"], "execution_failed");
        }
        // Terminal state does not widen the audience.
        let still_denied = dispatch(
            admin_context.clone(),
            "tasks.result",
            json!({"task_id":"team-task"}),
        )
        .await
        .unwrap_err();
        assert_eq!(still_denied.kind(), "forbidden");
        let got = dispatch(admin_context, "tasks.get", json!({"task_id":"team-task"}))
            .await
            .unwrap();
        assert_summary_shape(&got);
        let got = dispatch(owner_context, "tasks.get", json!({"task_id":"team-task"}))
            .await
            .unwrap();
        assert_summary_shape(&got);
    }

    /// Seed a terminal succeeded Task whose durable record names `digest`.
    async fn seed_succeeded_task(
        store: &AccessStore,
        owner: &VerifiedIdentity,
        task_id: &str,
        digest: &str,
    ) {
        dispatch(
            task_context(store, owner),
            "tasks.create",
            task_params(task_id, "agent-1"),
        )
        .await
        .unwrap();
        // The test statement helper takes a static SQL string; a leaked
        // per-test statement is the smallest way to seed a terminal row.
        let statement: &'static str = Box::leak(
            format!(
                "UPDATE agent_tasks SET state='succeeded',output_digest='{digest}' WHERE task_id='{task_id}'"
            )
            .into_boxed_str(),
        );
        store.execute_test_statement(statement).await.unwrap();
    }
    fn output_path(store: &AccessStore, digest: &str) -> std::path::PathBuf {
        store
            .storage_dir()
            .join("agent-payloads")
            .join("outputs")
            .join("sha256")
            .join(digest.trim_start_matches("sha256:"))
    }

    #[tokio::test]
    async fn result_reports_corrupt_output_instead_of_omitting_it() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let payloads = AgentPayloadStore::for_access_store(&store);
        let digest = payloads.store_output("hello").unwrap();
        seed_succeeded_task(&store, &owner, "corrupt-output", &digest).await;
        // Bytes that no longer match the recorded digest are corruption.
        std::fs::write(output_path(&store, &digest), b"tampered").unwrap();
        let error = dispatch(
            task_context(&store, &owner),
            "tasks.result",
            json!({"task_id":"corrupt-output"}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "internal_error");
        // A recorded digest whose bytes are gone is an outage, not silence.
        std::fs::remove_file(output_path(&store, &digest)).unwrap();
        let error = dispatch(
            task_context(&store, &owner),
            "tasks.result",
            json!({"task_id":"corrupt-output"}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "unavailable");
    }

    #[tokio::test]
    async fn result_output_is_bounded_or_paged() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let payloads = AgentPayloadStore::for_access_store(&store);
        let inline_cap = crate::dispatch::agent_payloads::MAX_INLINE_OUTPUT_BYTES;
        let big = "x".repeat(inline_cap + 4 * 1024);
        let big_digest = payloads.store_output(&big).unwrap();
        seed_succeeded_task(&store, &owner, "big-output", &big_digest).await;
        let result = dispatch(
            task_context(&store, &owner),
            "tasks.result",
            json!({"task_id":"big-output"}),
        )
        .await
        .unwrap();
        let inline = result["output"].as_str().unwrap();
        assert!(inline.len() <= inline_cap, "inline output must be bounded");
        assert_eq!(result["output_truncated"], true);
        assert_eq!(result["output_digest"], big_digest, "full retrieval key");

        let small_digest = payloads.store_output("small").unwrap();
        seed_succeeded_task(&store, &owner, "small-output", &small_digest).await;
        let result = dispatch(
            task_context(&store, &owner),
            "tasks.result",
            json!({"task_id":"small-output"}),
        )
        .await
        .unwrap();
        assert_eq!(result["output"], "small");
        assert_eq!(result["output_truncated"], false);
    }

    // B-I11: runtime failures keep their typed reason.
    #[test]
    fn runtime_errors_keep_their_typed_reason() {
        let table = [
            (
                TaskRuntimeError::Agent(AgentRuntimeError::Revoked),
                "authority_changed",
            ),
            (
                TaskRuntimeError::Agent(AgentRuntimeError::Lease(AuthorityLeaseError::Expired)),
                "authority_changed",
            ),
            (
                TaskRuntimeError::Agent(AgentRuntimeError::AuthorityUnavailable),
                "source_unavailable",
            ),
            (
                TaskRuntimeError::Agent(AgentRuntimeError::ResourceLimit),
                "quota_exceeded",
            ),
            (
                TaskRuntimeError::Agent(AgentRuntimeError::Cancelled),
                "cancelled",
            ),
            (
                TaskRuntimeError::Agent(AgentRuntimeError::ExecutorFailed),
                "service_unavailable",
            ),
            (
                TaskRuntimeError::Agent(AgentRuntimeError::PinnedDefinitionMismatch),
                "forbidden",
            ),
            (TaskRuntimeError::FencedConflict, "conflict"),
            (TaskRuntimeError::Unavailable, "service_unavailable"),
            (TaskRuntimeError::Saturated, "queue_saturated"),
            (TaskRuntimeError::InvalidLease, "internal_error"),
            (TaskRuntimeError::InvalidQuota, "internal_error"),
        ];
        for (error, kind) in table {
            let mapped = map_task_runtime_error("t-1", &error);
            assert_eq!(mapped.kind(), kind, "{error:?}");
        }
        let fenced = envelope(&map_task_runtime_error(
            "t-1",
            &TaskRuntimeError::FencedConflict,
        ));
        assert_eq!(fenced["existing_id"], "t-1");
        assert_eq!(
            envelope(&map_task_runtime_error(
                "t-1",
                &TaskRuntimeError::Agent(AgentRuntimeError::ExecutorFailed)
            ))["message"],
            "Agent execution backend failed"
        );
    }

    // B-I11: store denials collapse through the shared mapper.
    #[test]
    fn store_denials_collapse_to_one_non_enumerating_error() {
        for error in [
            AccessStoreError::NotAuthorized,
            AccessStoreError::IdentityUnavailable,
            AccessStoreError::ProjectAccessUnavailable,
            AccessStoreError::TeamUnavailable,
            AccessStoreError::ForeignKeyViolation,
        ] {
            let mapped = map(error);
            assert_eq!(mapped.kind(), "forbidden");
            assert_eq!(envelope(&mapped)["message"], "access denied");
        }
        assert_eq!(map(AccessStoreError::Locked).kind(), "service_unavailable");
        assert_eq!(map(AccessStoreError::Corrupt).kind(), "service_unavailable");
    }

    // B-I12(a): installation is not a Task owner.
    #[test]
    fn installation_owner_is_rejected_as_invalid_input() {
        let error = owner(&json!({"owner_kind":"installation","owner_id":"local"})).unwrap_err();
        assert_eq!(error.kind(), "invalid_param");
        assert_eq!(envelope(&error)["param"], "owner_kind");
        assert!(owner(&json!({"owner_kind":"personal","owner_id":"p1"})).is_ok());
        assert!(owner(&json!({"owner_kind":"team","owner_id":"t1"})).is_ok());
        assert!(owner(&json!({"owner_kind":"project","owner_id":"pr1"})).is_ok());
    }
    #[tokio::test]
    async fn installation_owned_task_create_is_invalid_and_nothing_is_stored() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let mut params = task_params("install-task", "agent-1");
        params["owner_kind"] = json!("installation");
        params["owner_id"] = json!("local");
        let error = dispatch(task_context(&store, &owner), "tasks.create", params)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_param");
        assert_eq!(envelope(&error)["param"], "owner_kind");
        assert!(
            store
                .get_agent_task("install-task".into())
                .await
                .unwrap()
                .is_none()
        );
    }

    // B-I12(b): caller-supplied epochs are refused before anything is stored.
    #[tokio::test]
    async fn denied_raw_input_create_does_not_materialize_payload() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let mut params = task_params("denied-raw", "agent-1");
        params.as_object_mut().unwrap().remove("input_digest");
        params["input"] = json!("caller-controlled raw input");
        let stranger = task_context(&store, &browser("stranger-subject"));

        let error = dispatch(stranger, "tasks.create", params)
            .await
            .unwrap_err();

        assert_eq!(error.kind(), "forbidden");
        assert!(
            !store
                .storage_dir()
                .join("agent-payloads")
                .join("task-inputs")
                .exists(),
            "authorization must happen before Task-input payload writes"
        );
        assert!(
            store
                .get_agent_task("denied-raw".into())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn create_refuses_caller_epochs_and_nothing_is_stored() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let context = task_context(&store, &owner);
        for key in ["authority_epoch", "publication_epoch"] {
            let mut params = task_params("epoch-task", "agent-1");
            params[key] = json!(99);
            let error = dispatch(context.clone(), "tasks.create", params)
                .await
                .unwrap_err();
            assert_eq!(error.kind(), "invalid_param");
            assert_eq!(envelope(&error)["param"], key);
        }
        assert!(
            store
                .get_agent_task("epoch-task".into())
                .await
                .unwrap()
                .is_none()
        );
        let created = dispatch(
            context,
            "tasks.create",
            task_params("epoch-task", "agent-1"),
        )
        .await
        .unwrap();
        assert_eq!(created["task_id"], "epoch-task");
        assert_eq!(created["state"], "created");
    }

    // B-I12(c): a taken identifier is indistinguishable from a denial.
    #[tokio::test]
    async fn taken_identifier_is_indistinguishable_from_denial() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let context = task_context(&store, &owner);
        dispatch(
            context.clone(),
            "tasks.create",
            task_params("taken", "agent-1"),
        )
        .await
        .unwrap();
        // Same identifier, different intent content.
        let mut reused = task_params("taken", "agent-1");
        reused["idempotency_key"] = json!("another-key");
        let duplicate = dispatch(context.clone(), "tasks.create", reused)
            .await
            .unwrap_err();
        // A stranger with no principal is denied for a free identifier.
        let stranger = task_context(&store, &browser("stranger-subject"));
        let unauthorized = dispatch(stranger, "tasks.create", task_params("free", "agent-1"))
            .await
            .unwrap_err();
        assert_eq!(duplicate.kind(), "forbidden");
        assert_eq!(envelope(&duplicate), envelope(&unauthorized));
        assert_eq!(envelope(&duplicate)["message"], "access denied");
        // Same identifier and key, different input: still a denial.
        let mut drifted = task_params("taken", "agent-1");
        drifted["input"] = json!("different input");
        let drifted = dispatch(context.clone(), "tasks.create", drifted)
            .await
            .unwrap_err();
        assert_eq!(envelope(&drifted), envelope(&unauthorized));
        // An exact replay keeps the store's idempotent-create contract.
        let replay = dispatch(context, "tasks.create", task_params("taken", "agent-1"))
            .await
            .unwrap();
        assert_eq!(replay["task_id"], "taken");
        // The store's own duplicate signals map the same way.
        for raced in [
            AccessStoreError::IntegrityViolation {
                check: "task_idempotency",
            },
            AccessStoreError::IntegrityViolation { check: "task_id" },
        ] {
            assert_eq!(envelope(&map_create(raced)), envelope(&duplicate));
        }
        assert_eq!(
            map_create(AccessStoreError::Corrupt).kind(),
            "service_unavailable"
        );
        assert_eq!(
            map_create(AccessStoreError::Unavailable("disk gone".into())).kind(),
            "service_unavailable"
        );
        // The original record is untouched.
        let stored = store.get_agent_task("taken".into()).await.unwrap().unwrap();
        assert_eq!(stored.intent.idempotency_key, "taken-key");
        assert_eq!(stored.intent.input_digest, task_input_digest());
        assert_eq!(stored.state, TaskState::Created);
    }

    // B-I12(d): the pinned Agent revision is revalidated before execution.
    #[test]
    fn pinned_revision_check_rejects_every_drift() {
        use labby_primitives::agent::{AgentRevision, RunningRevocationPolicy};
        let created = AgentDefinition {
            id: "a1".into(),
            owner: OwnerScope::Personal(PrincipalId::new(BOOTSTRAP_PRINCIPAL).unwrap()),
            revision: AgentRevision {
                version: 1,
                content_digest: digest('a'),
                repository_digest: digest('b'),
                image_digest: digest('c'),
                harness_digest: digest('d'),
                loadout_digest: digest('e'),
                catalog_generation: "catalog-1".into(),
                credential_references: Vec::new(),
            },
            state: AgentState::Active,
            required_capabilities: vec![Capability::ScopeOperate],
            authority_epoch: 1,
            publication_epoch: 1,
            revocation_policy: RunningRevocationPolicy::StopAtSafeBoundary,
        };
        let intent = TaskIntent {
            id: "t-1".into(),
            idempotency_key: "k-1".into(),
            owner: created.owner.clone(),
            project: None,
            creator: PrincipalId::new(BOOTSTRAP_PRINCIPAL).unwrap(),
            agent_id: created.id.clone(),
            agent_version: created.revision.version,
            agent_revision_digest: created.revision.content_digest.clone(),
            input_digest: digest('1'),
            catalog_generation: created.revision.catalog_generation.clone(),
            authority_fingerprint: "fp".into(),
        };
        assert!(pinned_revision_matches(&created, &intent));
        let mut bumped = created.clone();
        bumped.revision.version += 1;
        assert!(!pinned_revision_matches(&bumped, &intent));
        let mut rewritten = created.clone();
        rewritten.revision.content_digest = digest('f');
        assert!(!pinned_revision_matches(&rewritten, &intent));
        let mut suspended = created.clone();
        suspended.state = AgentState::Suspended;
        assert!(!pinned_revision_matches(&suspended, &intent));
        let mut moved = created;
        moved.owner = OwnerScope::Team(TeamId::new("other-team").unwrap());
        assert!(!pinned_revision_matches(&moved, &intent));
    }
    /// Bind exactly the parameters the shared catalog marks required, so the
    /// advertised schema is proven sufficient rather than merely necessary.
    fn required_only_params(action: &str, values: &[(&str, &str)]) -> Value {
        let spec = ACTIONS.iter().find(|a| a.name == action).unwrap();
        let mut params = serde_json::Map::new();
        for param in spec.params.iter().filter(|param| param.required) {
            let value = values
                .iter()
                .find(|(name, _)| *name == param.name)
                .unwrap_or_else(|| panic!("no test value for required param {}", param.name))
                .1;
            params.insert(param.name.to_owned(), json!(value));
        }
        Value::Object(params)
    }

    #[tokio::test]
    async fn create_with_exactly_the_required_params_succeeds() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let params = required_only_params(
            "tasks.create",
            &[
                ("task_id", "required-only-task"),
                ("idempotency_key", "required-only-key"),
                ("owner_kind", "personal"),
                ("owner_id", BOOTSTRAP_PRINCIPAL),
                ("agent_id", "agent-1"),
                ("input", "hello"),
            ],
        );
        let created = dispatch(task_context(&store, &owner), "tasks.create", params)
            .await
            .unwrap();
        assert_eq!(created["task_id"], "required-only-task");
        let stored = store
            .get_agent_task("required-only-task".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.intent.input_digest,
            labby_primitives::digest::Sha256Digest::of(b"hello").to_string(),
            "the input digest is derived from the materialized input"
        );
    }

    #[tokio::test]
    async fn queue_lease_covers_the_runtime_bound() {
        let (_dir, store, owner) = fixture().await;
        let context = task_context(&store, &owner);
        let now = now().unwrap();
        let request = authority_request(
            &context,
            "tasks.queue",
            &OwnerScope::Personal(PrincipalId::new(BOOTSTRAP_PRINCIPAL).unwrap()),
            "any-task".to_owned(),
            Capability::ScopeOperate,
            now,
        )
        .unwrap();
        let lease = authorize_action(&store, request).await.unwrap();
        assert!(
            lease.expires_at_millis() - now >= TASK_MAX_RUNTIME_MILLIS,
            "a tasks.queue lease must cover the runtime bound, got {} ms",
            lease.expires_at_millis() - now
        );
    }

    #[tokio::test]
    async fn queue_lease_declares_every_runtime_boundary() {
        let (_dir, store, owner) = fixture().await;
        let context = task_context(&store, &owner);
        let now = now().unwrap();
        let personal = OwnerScope::Personal(PrincipalId::new(BOOTSTRAP_PRINCIPAL).unwrap());
        let request = authority_request(
            &context,
            "tasks.queue",
            &personal,
            "any-task".to_owned(),
            Capability::ScopeOperate,
            now,
        )
        .unwrap();
        let lease = authorize_action(&store, request).await.unwrap();
        let epochs = refresh_authority_epochs(&store, owner, personal, Capability::ScopeOperate)
            .await
            .unwrap();
        for boundary in [
            AuthoritySafeBoundary::BeforeDispatch,
            AuthoritySafeBoundary::BeforeExternalEffect,
            AuthoritySafeBoundary::BeforeCommit,
        ] {
            assert_eq!(
                lease.validate_at(boundary, now, &epochs),
                Ok(()),
                "{boundary:?}"
            );
        }
    }

    #[tokio::test]
    async fn queue_denies_when_pinned_agent_revision_drifted() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let context = task_context(&store, &owner);
        dispatch(
            context.clone(),
            "tasks.create",
            task_params("pinned", "agent-1"),
        )
        .await
        .unwrap();
        // A new Agent revision invalidates the pin.
        agents::dispatch(
            agent_context(&store, &owner),
            "agents.update",
            json!({"agent_id":"agent-1","content_digest":digest('f')}),
        )
        .await
        .unwrap();
        let error = dispatch(context.clone(), "tasks.queue", json!({"task_id":"pinned"}))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "forbidden");
        assert_eq!(envelope(&error)["message"], "access denied");
        let stored = store
            .get_agent_task("pinned".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.state, TaskState::Created, "no lease was acquired");
        assert_eq!(stored.attempt, 0);
        // The authoritative execution-time check denies for a drifted record
        // even when the caller already holds an authority lease.
        let lease = authorize(
            &context,
            "tasks.queue",
            &stored.intent.owner,
            stored.intent.id.clone(),
            Capability::ScopeOperate,
            now().unwrap(),
        )
        .await
        .unwrap();
        let error = execute_queued(
            &context,
            &stored,
            lease,
            Cancellation::new(),
            now().unwrap(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "forbidden");
    }
    #[tokio::test]
    async fn queue_denies_when_pinned_agent_is_suspended() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let context = task_context(&store, &owner);
        dispatch(
            context.clone(),
            "tasks.create",
            task_params("suspended-pin", "agent-1"),
        )
        .await
        .unwrap();
        agents::dispatch(
            agent_context(&store, &owner),
            "agents.suspend",
            json!({"agent_id":"agent-1"}),
        )
        .await
        .unwrap();
        let error = dispatch(context, "tasks.queue", json!({"task_id":"suspended-pin"}))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "forbidden");
        let stored = store
            .get_agent_task("suspended-pin".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.state, TaskState::Created);
    }

    #[cfg(not(feature = "proxy-testkit"))]
    #[tokio::test]
    async fn queued_task_without_live_owner_can_be_resumed() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let context = task_context(&store, &owner);
        dispatch(
            context.clone(),
            "tasks.create",
            task_params("orphaned-queue", "agent-1"),
        )
        .await
        .unwrap();
        let transition_now = i64::try_from(now().unwrap()).unwrap();
        store
            .transition_agent_task(
                "orphaned-queue".into(),
                TaskState::Created,
                TaskState::Queued,
                owner.safe_fingerprint(),
                0,
                transition_now,
            )
            .await
            .unwrap();

        let resumed = dispatch(context, "tasks.queue", json!({"task_id":"orphaned-queue"}))
            .await
            .unwrap();
        assert_eq!(resumed["state"], "queued");
        let stored = wait_for_task_terminal(&store, "orphaned-queue").await;
        assert_eq!(stored.state, TaskState::Failed);
        assert_eq!(stored.attempt, 1);
        assert_eq!(stored.error_code.as_deref(), Some("execution_failed"));
    }

    // Positive counterpart of the release-profile guard below: with the harness
    // hook enabled, the deterministic executor stands in for a real provider,
    // so a Task it settles `succeeded` must record a digest whose bytes are in
    // the output CAS. `tasks.result` re-reads by that digest and must never
    // fail `unavailable` for output the executor itself claimed to produce.
    #[cfg(feature = "proxy-testkit")]
    #[tokio::test]
    async fn deterministic_task_output_is_materialized_for_result() {
        agents::install_test_deterministic_executors();
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let context = task_context(&store, &owner);
        dispatch(
            context.clone(),
            "tasks.create",
            task_params("deterministic", "agent-1"),
        )
        .await
        .unwrap();
        let queued = dispatch(
            context.clone(),
            "tasks.queue",
            json!({"task_id":"deterministic"}),
        )
        .await
        .unwrap();
        assert_eq!(queued["state"], "queued");
        let stored = wait_for_task_terminal(&store, "deterministic").await;
        assert_eq!(
            stored.state,
            TaskState::Succeeded,
            "{:?}",
            stored.error_code
        );
        let digest = stored
            .output_digest
            .clone()
            .expect("a succeeded Task records its output digest");
        let result = dispatch(context, "tasks.result", json!({"task_id":"deterministic"}))
            .await
            .unwrap();
        assert_eq!(result["state"], "succeeded");
        assert_eq!(result["output_digest"], digest);
        assert_eq!(result["output_truncated"], false);
        let output = result["output"]
            .as_str()
            .unwrap_or_else(|| panic!("materialized output text: {result}"));
        assert_eq!(
            AgentPayloadStore::for_access_store(&store)
                .load_output(&digest)
                .unwrap(),
            output
        );
    }

    // Release-profile guard: without `proxy-testkit` the deterministic branch
    // is inert. Queue admission remains durable, while the owned attempt settles
    // as failed through the normal fenced runtime when no product executor can
    // materialize the pinned input/provider.
    #[cfg(not(feature = "proxy-testkit"))]
    #[tokio::test]
    async fn unavailable_executor_settles_failed_without_testkit() {
        let (_dir, store, owner) = fixture().await;
        create_agent(&store, &owner, "agent-1").await;
        let context = task_context(&store, &owner);
        dispatch(
            context.clone(),
            "tasks.create",
            task_params("closed", "agent-1"),
        )
        .await
        .unwrap();
        let queued = dispatch(context, "tasks.queue", json!({"task_id":"closed"}))
            .await
            .unwrap();
        assert_eq!(queued["state"], "queued");
        let stored = wait_for_task_terminal(&store, "closed").await;
        assert_eq!(stored.state, TaskState::Failed);
        assert_eq!(stored.error_code.as_deref(), Some("execution_failed"));
        assert_eq!(stored.output_digest, None);
    }
}
