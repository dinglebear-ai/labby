//! Runs automations: takes clients' changes, claims what is due, starts each
//! run's session and records how it ends.
//!
//! Every change is stored before it shows or starts anything. One lock covers
//! them all, so a schedule, a client and a session's end cannot cross.

use ahp_types::commands::{
    FetchAutomationRunsParams, ListAutomationTriggerDefinitionsParams, RunAutomationParams,
};
use ahp_types::state::{
    AutomationCancelledRunLifecycle, AutomationCompletedRunLifecycle, AutomationDefinition,
    AutomationEventTrigger, AutomationFailedRunLifecycle, AutomationManualRunOrigin,
    AutomationPendingRunLifecycle, AutomationRunLifecycle, AutomationRunOrigin, AutomationRunState,
    AutomationRunningRunLifecycle, AutomationTriggeredRunOrigin, ErrorInfo,
};
use jiff::Timestamp;

use super::*;
use crate::host::automations::webhook::{self, Verdict, WEBHOOK};
use crate::host::automations::{
    Admission, Answered, AutomationRecord, OwnerGate, RunRecord, webhooks_of,
};
use crate::host::dispatchable::{AUTOMATIONS_URI, automation_id_of, new_run_uri};
use crate::host::state::{AutomationAction, Conversation, RunEnd, Signal};
use crate::store::SqliteSessionStore;

mod settlement;
pub(crate) mod webhooks;

/// How soon to look again for a run that waits for room.
const RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// Longest request id kept.
const MAX_REQUEST_ID: usize = 512;

const HOST_RESTARTED: &str = "hostRestarted";

pub(super) struct Automations {
    store: SqliteSessionStore,
    gate: Arc<dyn OwnerGate>,
    changes: tokio::sync::Mutex<()>,
    /// Why each run that waits does, so that the log says it once.
    waits: Mutex<HashMap<String, &'static str>>,
    // Accepted runs hold a lease from before durable claim through final
    // settlement. A callback spawned from that run clones the same token.
    update_runs: Mutex<HashMap<String, crate::host::UpdateLease>>,
    // An uncertain settlement remains a blocker without collecting one
    // permanently retained allocation for each failed historical run.
    uncertain_update_work: settlement::Uncertainty,
}

impl Automations {
    fn retain_update_run(&self, run: &RunRecord, lease: crate::host::UpdateLease) {
        self.update_runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(run.state.resource.clone(), lease);
    }

    fn update_run_lease(&self, run: &RunRecord) -> Option<crate::host::UpdateLease> {
        self.update_runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&run.state.resource)
            .cloned()
    }

    fn release_update_run(&self, run: &RunRecord) {
        self.update_runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&run.state.resource);
    }

    fn retain_uncertain_update_work(&self, run: &RunRecord) {
        let lease = self
            .update_runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&run.state.resource);
        if let Some(lease) = lease {
            self.uncertain_update_work.retain(lease);
        }
    }

    fn protect_update_claim(&self, lease: crate::host::UpdateLease) -> settlement::PendingOutcome {
        self.uncertain_update_work.protect(lease)
    }

    /// Log that a run waits, unless that was said before.
    fn waits(&self, run: &RunRecord, why: &'static str, next: &str) {
        let mut waits = self.waits.lock().unwrap_or_else(PoisonError::into_inner);
        if waits.insert(run.state.resource.clone(), why) != Some(why) {
            tracing::warn!(
                surface = "agent_host",
                action = "automation.wait",
                automation = last_part(&run.state.automation),
                run = last_part(&run.state.resource),
                why,
                next,
                "a run waits to start"
            );
        }
    }

    fn waits_no_more(&self, run: &str) {
        let mut waits = self.waits.lock().unwrap_or_else(PoisonError::into_inner);
        waits.remove(run);
    }
}

/// The id in a URI, as the log names things.
fn last_part(uri: &str) -> &str {
    uri.rsplit('/').next().unwrap_or(uri)
}

fn log_queued(run: &RunRecord) {
    let trigger = run.trigger();
    tracing::info!(
        surface = "agent_host",
        action = "automation.queue",
        automation = last_part(&run.state.automation),
        run = last_part(&run.state.resource),
        trigger = trigger.map_or("manual", |origin| origin.trigger_id.as_str()),
        scheduled_for = trigger.and_then(|origin| origin.scheduled_for.as_deref()),
        "a run is queued"
    );
}

fn log_ended(run: &RunRecord) {
    let automation = last_part(&run.state.automation);
    let id = last_part(&run.state.resource);
    let session = run.state.primary_session.as_deref().map(last_part);
    let AutomationRunLifecycle::Failed(failed) = &run.state.lifecycle else {
        let cancelled = matches!(run.state.lifecycle, AutomationRunLifecycle::Cancelled(_));
        tracing::info!(
            surface = "agent_host",
            action = "automation.end",
            automation,
            run = id,
            session,
            outcome = if cancelled { "cancelled" } else { "completed" },
            "a run ended"
        );
        return;
    };
    // What an agent says of its failure can hold what was said to it.
    let own = session.is_none() || failed.error.error_type == HOST_RESTARTED;
    let why = if own {
        failed.error.message.as_str()
    } else {
        "the agent could not start or finish; open the run or its session to see what it said"
    };
    tracing::warn!(
        surface = "agent_host",
        action = "automation.end",
        automation,
        run = id,
        session,
        outcome = "failed",
        error_type = failed.error.error_type,
        why,
        "a run failed"
    );
}

fn error_info(error_type: &str, message: impl Into<String>) -> Box<ErrorInfo> {
    Box::new(ErrorInfo {
        error_type: error_type.to_owned(),
        message: message.into(),
        stack: None,
        meta: None,
        extra: serde_json::Map::default(),
    })
}

fn new_run(
    owner: OwnerId,
    automation: String,
    origin: AutomationRunOrigin,
    request_id: Option<String>,
    now: Timestamp,
) -> RunRecord {
    RunRecord {
        owner,
        request_id,
        state: AutomationRunState {
            resource: new_run_uri(),
            automation,
            origin,
            lifecycle: AutomationRunLifecycle::Pending(AutomationPendingRunLifecycle {
                created_at: now.to_string(),
            }),
            sessions: Vec::new(),
            primary_session: None,
            meta: None,
        },
        event: None,
        answered: None,
    }
}

/// The run once it ended, or `None` when it already had.
fn ended(run: &RunRecord, end: RunEnd) -> Option<RunRecord> {
    let (created_at, started_at) = match &run.state.lifecycle {
        AutomationRunLifecycle::Pending(at) => (at.created_at.clone(), None),
        AutomationRunLifecycle::Running(at) => (at.created_at.clone(), Some(at.started_at.clone())),
        _ => return None,
    };
    let completed_at = Timestamp::now().to_string();
    let lifecycle = match end {
        RunEnd::Completed(usage, _) => {
            AutomationRunLifecycle::Completed(AutomationCompletedRunLifecycle {
                started_at: started_at.unwrap_or_else(|| created_at.clone()),
                created_at,
                completed_at,
                usage,
            })
        }
        RunEnd::Failed(error) => AutomationRunLifecycle::Failed(AutomationFailedRunLifecycle {
            created_at,
            started_at,
            completed_at,
            error: *error,
        }),
        RunEnd::Cancelled => AutomationRunLifecycle::Cancelled(AutomationCancelledRunLifecycle {
            created_at,
            started_at,
            completed_at,
        }),
    };
    let mut run = run.clone();
    run.state.lifecycle = lifecycle;
    run.answered = None;
    Some(run)
}

/// What a definition's session template starts.
struct Plan {
    provider: ProviderKind,
    directories: Vec<String>,
    account: Option<AccountId>,
    config: serde_json::Map<String, Value>,
}

fn plan(agents: &[AgentInfo], definition: &AutomationDefinition) -> Result<Plan, String> {
    let template = &definition.session;
    let (agent, provider) =
        pick_agent(agents, template.provider.as_deref()).map_err(|error| error.message)?;
    let directories = template.working_directories.clone().unwrap_or_default();
    one_directory(agent, &directories).map_err(|error| error.message)?;
    if directories
        .iter()
        .any(|directory| dispatchable::uri_path(directory).is_none())
    {
        return Err("working directories must be local file: URIs".to_owned());
    }
    if provider != ProviderKind::Claude && webhooks_of(definition).any(webhook::only_reads) {
        return Err(format!(
            "the {} agent cannot be kept to reading; choose Claude, or set the webhook's `readOnly` to false if you alone write what its events say",
            provider.as_str()
        ));
    }
    let mut config = template.config.clone().unwrap_or_default();
    let account = take_account(&mut config).map_err(|error| error.message)?;
    Ok(Plan {
        provider,
        directories,
        account,
        config,
    })
}

impl<S, P, A, M> Host<S, P, A, M>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    /// Serve automations, and run the ones in `store` that `gate` still admits
    /// the owner of, until the host is dropped. Call once, before the first
    /// connection. A run that Labby stopped in the middle of has failed, and is
    /// not started again.
    pub async fn start_automations(
        &self,
        store: SqliteSessionStore,
        gate: Arc<dyn OwnerGate>,
    ) -> crate::Result<JoinHandle<()>> {
        // Reconciliation is real work: acquire before loading and rewriting
        // the durable ledger, and classify original rows before restart
        // handling mutates their local lifecycle.
        let startup_lease = self
            .inner
            .dispatcher
            .enter_automation_work()
            .ok_or_else(|| {
                crate::AgentHostError::Conflict(
                    "Labby update admission is paused; automation startup deferred".to_owned(),
                )
            })?;
        let (mut records, mut runs, incomplete) = store.load_automations_observed().await?;
        let uncertain_update_work = settlement::Uncertainty::default();
        if incomplete || runs.iter().any(settlement::prior_outcome_unknown) {
            uncertain_update_work.retain(startup_lease.clone());
        }
        for record in &mut records {
            record.not_ahead_of(Timestamp::now());
        }
        for run in &mut runs {
            if run.event.is_some() && run.wait_again() {
                tracing::info!(
                    surface = "agent_host",
                    action = "automation.queue",
                    automation = last_part(&run.state.automation),
                    run = last_part(&run.state.resource),
                    "Labby stopped before the agent was asked, so the run starts again"
                );
            }
            if matches!(run.state.lifecycle, AutomationRunLifecycle::Running(_)) {
                let why = error_info(
                    HOST_RESTARTED,
                    "Labby restarted during the run, which is not repeated; look in its session for what was done, and run the automation again if needed",
                );
                if let Some(failed) = ended(run, RunEnd::Failed(why)) {
                    *run = failed;
                    log_ended(run);
                    if let Err(error) = store.put_run(run).await {
                        tracing::warn!(
                            surface = "agent_host",
                            action = "automation.settle",
                            automation = last_part(&run.state.automation),
                            run = last_part(&run.state.resource),
                            kind = error.kind(),
                            "could not store that a run was cut off; Labby tries again at its next start"
                        );
                    }
                }
            }
        }
        let (signals, mut woken) = mpsc::unbounded_channel();
        let mut update_runs = HashMap::new();
        for run in runs.iter().filter(|run| !run.is_over()) {
            let lease = self
                .inner
                .dispatcher
                .enter_automation_work()
                .ok_or_else(|| {
                    crate::AgentHostError::Conflict(
                        "Labby update admission is paused; automation startup deferred".to_owned(),
                    )
                })?;
            update_runs.insert(run.state.resource.clone(), lease);
        }
        let automations = Automations {
            store,
            gate,
            changes: tokio::sync::Mutex::new(()),
            waits: Mutex::default(),
            update_runs: Mutex::new(update_runs),
            uncertain_update_work,
        };
        if self.inner.automations.set(automations).is_err() {
            return Err(crate::AgentHostError::Conflict(
                "automations are already served".to_owned(),
            ));
        }
        self.inner
            .dispatcher
            .lock()
            .start_automations(records, runs, signals);
        let weak = Arc::downgrade(&self.inner);
        Ok(tokio::spawn(async move {
            loop {
                let waits = {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    tick(&inner, Timestamp::now()).await;
                    !inner.dispatcher.lock().pending_runs().is_empty()
                };
                // Schedules are due on the minute.
                let past = Timestamp::now().as_millisecond().rem_euclid(60_000);
                let next = 60_000 - u64::try_from(past).unwrap_or(0);
                let next = std::time::Duration::from_millis(next);
                let next = if waits { next.min(RETRY) } else { next };
                match tokio::time::timeout(next, woken.recv()).await {
                    Err(_) | Ok(Some(Signal::Wake)) => {}
                    Ok(None) => return,
                    Ok(Some(Signal::Ended { run, end })) => {
                        if let Some(inner) = weak.upgrade()
                            && let Some(automations) = inner.automations.get()
                        {
                            let _changing = automations.changes.lock().await;
                            drop(settle(&inner, automations, &run, end).await);
                        }
                    }
                }
            }
        }))
    }

    /// What the scheduler does at `now`.
    #[cfg(test)]
    pub(in crate::host) async fn tick_automations(&self, now: Timestamp) {
        tick(&self.inner, now).await;
    }
}

/// Claim what is due, start what waits, and stop the agents of runs long over.
async fn tick<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, now: Timestamp)
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let Some(automations) = inner.automations.get() else {
        return;
    };
    let _changing = automations.changes.lock().await;
    let due = inner.dispatcher.lock().due_automations(now);
    for (record, busy) in due {
        if let Err(error) = claim(inner, automations, &record, busy, now).await {
            // Nothing was claimed, so the next look tries again.
            tracing::warn!(
                surface = "agent_host",
                action = "automation.claim",
                automation = last_part(&record.resource),
                kind = error.kind(),
                "could not store an automation's run, so it does not start; Labby tries again within a minute"
            );
        }
    }
    let pending = inner.dispatcher.lock().pending_runs();
    for run in pending {
        start(inner, automations, run).await;
    }
    inner.dispatcher.lock().take_idle();
}

async fn claim<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    automations: &Automations,
    record: &AutomationRecord,
    busy: bool,
    now: Timestamp,
) -> crate::Result<()> {
    // An already accepted pending run can still start while admission
    // closes; a new schedule occurrence cannot be claimed.
    let Some(lease) = inner.dispatcher.enter_automation_work() else {
        return Ok(());
    };
    let mut next = record.clone();
    let Some(origin) = next.take_due(now, busy) else {
        if next != *record {
            automations.store.put_automation(&next).await?;
            inner.dispatcher.lock().set_automation(next);
        }
        return Ok(());
    };
    let run = new_run(
        next.owner.clone(),
        next.resource.clone(),
        AutomationRunOrigin::Trigger(origin),
        None,
        now,
    );
    let claim = automations.protect_update_claim(lease);
    match automations.store.claim_run(&run, Some(&next)).await {
        Ok(()) => {
            log_queued(&run);
            automations.retain_update_run(&run, claim.confirmed());
            inner.dispatcher.lock().add_run(run, Some(next));
        }
        // The occurrence had its run before its trigger was changed and back.
        Err(crate::AgentHostError::Store(error))
            if error.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) =>
        {
            // This occurrence was refused by the existing unique constraint;
            // no new run was accepted by this claim.
            drop(claim.confirmed());
            next.run_count = record.run_count;
            next.definition.enabled = record.definition.enabled;
            automations.store.put_automation(&next).await?;
            inner.dispatcher.lock().set_automation(next);
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

/// What the owner asks now of an event that waited, or why it is not to be
/// answered any more. `None` for a run that no event made.
fn asked_now<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    run: &RunRecord,
) -> Option<Result<(AutomationEventTrigger, webhook::Event), String>> {
    let event = run.event.as_ref()?;
    let id = &run.trigger()?.trigger_id;
    let record = inner
        .dispatcher
        .lock()
        .automation(&run.owner, &run.state.automation)?;
    let gone = |why: &str| Some(Err(format!("{why} after its event came")));
    if record.is_switched_off(Timestamp::now()) {
        return gone("the automation was turned off");
    }
    let Some(trigger) = record.webhooks().find(|trigger| trigger.id == *id) else {
        return gone("its webhook was removed");
    };
    match webhook::read(trigger, event.id.clone(), event.body.clone()) {
        Verdict::Run(event) => Some(Ok((trigger.clone(), *event))),
        Verdict::Skip(why) | Verdict::Unreadable(why) => {
            gone(&format!("its webhook was changed ({why})"))
        }
        Verdict::Forged => None,
    }
}

/// Start a run's session, or record why it cannot. It goes on waiting when
/// there is no room for it now.
async fn start<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    automations: &Automations,
    mut run: RunRecord,
) where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let triggered = run.trigger().is_some();
    let answered = match asked_now(inner, &run) {
        None => None,
        Some(Ok((trigger, mut event))) => {
            let call = event.answered.take();
            run.event = Some(Arc::new(event));
            call.map(|call| Answered { trigger, call })
        }
        Some(Err(why)) => {
            let end = RunEnd::Failed(error_info("webhookChanged", why));
            drop(settle(inner, automations, &run.state.resource, end).await);
            return;
        }
    };
    let has_room = |running: bool| {
        let starting = inner.starting.load(Ordering::SeqCst);
        running || inner.dispatcher.lock().has_room(starting, triggered)
    };
    let no_room = || {
        automations.waits(
            &run,
            "too many agents are running",
            "it starts when one stops; scheduled runs use at most half of the places",
        );
    };
    let conversation = run.event.as_ref().and_then(|e| e.conversation.clone());
    let mut known = None;
    if let Some(conversation) = &conversation {
        let find = || {
            let core = inner.dispatcher.lock();
            core.conversation_of(&run, conversation)
        };
        let mut found = find();
        if matches!(found, Conversation::New) {
            // Its session may not have been read back since Labby started.
            if !has_room(false) {
                no_room();
                return;
            }
            if restore(inner, Some(run.owner.clone())).await.is_err() {
                automations.waits(
                    &run,
                    "its conversation's session could not be looked up",
                    "Labby tries again every few seconds; check that it can read its session index",
                );
                return;
            }
            found = find();
        }
        match found {
            Conversation::New => {}
            Conversation::Open { session, running } => known = Some((session, running)),
            Conversation::Busy => {
                automations.waits(
                    &run,
                    "its conversation is busy",
                    "it goes on when the turn or run before it is over; answer or stop that one if it is stuck",
                );
                return;
            }
        }
    }
    let running = known.as_ref().is_some_and(|(_, running)| *running);
    if !has_room(running) {
        no_room();
        return;
    }
    let refused = match automations.gate.admits(&run.owner).await {
        Admission::Yes => None,
        Admission::No(why) => Some(error_info("ownerNotAllowed", why)),
        Admission::Unknown(why) => {
            automations.waits(
                &run,
                "its owner cannot be checked",
                &format!("{why}; Labby tries again every few seconds"),
            );
            return;
        }
    };
    let (record, agents) = {
        let core = inner.dispatcher.lock();
        let record = core.automation(&run.owner, &run.state.automation);
        (record, core.agents())
    };
    let Some(record) = record else {
        return;
    };
    let uri = run.state.resource.clone();
    let planned = refused.map_or_else(
        || {
            plan(&agents, &record.definition).map_err(|why| {
                let why = format!("{why}; change the automation's session, then run it again");
                error_info("invalidSessionTemplate", why)
            })
        },
        Err,
    );
    let plan = match planned {
        Ok(plan) => plan,
        Err(error) => {
            // One that cannot be stored waits, and is refused again.
            drop(settle(inner, automations, &uri, RunEnd::Failed(error)).await);
            return;
        }
    };
    if known.is_none() && !inner.storm.admit_quietly(&inner.limits, triggered) {
        automations.waits(
            &run,
            "too many sessions were created in the last minute",
            "it starts within a minute or so; scheduled runs use at most half of that limit",
        );
        return;
    }
    let continued = known.is_some();
    let session = known.map_or_else(
        || dispatchable::session_uri(&uuid::Uuid::new_v4().to_string()),
        |(session, _)| session,
    );
    let waited = run.clone();
    run.answered = answered;
    if let AutomationRunLifecycle::Pending(pending) = &run.state.lifecycle {
        run.state.lifecycle = AutomationRunLifecycle::Running(AutomationRunningRunLifecycle {
            created_at: pending.created_at.clone(),
            started_at: Timestamp::now().to_string(),
        });
    }
    run.state.sessions = vec![session.clone()];
    run.state.primary_session = Some(session.clone());
    let mut message = record.definition.message;
    if let Some(event) = &run.event {
        message.text = event.told(&message.text);
    }
    if inner.dispatcher.lock().is_ending() {
        // Stored as started, it would have failed after the restart.
        return;
    }
    // Stored first: after a stop from here on, it counts as started. Only one
    // whose event still stands there starts again.
    if let Err(error) = automations.store.put_run(&run).await {
        automations.waits(
            &run,
            "its start could not be stored",
            &format!(
                "check that Labby can write its session index ({})",
                error.kind()
            ),
        );
        return;
    }
    let event = run.event.take();
    if continued {
        let goes_on = {
            let mut core = inner.dispatcher.lock();
            // It can have been deleted, put away or gone back since.
            let now = conversation.map(|conversation| core.conversation_of(&run, &conversation));
            let same =
                matches!(now, Some(Conversation::Open { session: now, .. }) if now == session);
            if same {
                core.set_run(&run);
                core.continue_run_session(&run, &session, &message);
            }
            same
        };
        if !goes_on {
            automations.waits(
                &run,
                "the session of its conversation changed just then",
                "Labby looks for it again within a few seconds",
            );
            // Unstored, it still starts again after a restart, for its event.
            drop(automations.store.put_run(&waited).await);
            return;
        }
    }
    automations.waits_no_more(&uri);
    tracing::info!(
        surface = "agent_host",
        action = "automation.start",
        automation = last_part(&run.state.automation),
        run = last_part(&uri),
        session = last_part(&session),
        // A conversation keeps the agent it began with.
        provider = (!continued).then(|| plan.provider.as_str()),
        continued,
        "a run starts"
    );
    if continued {
        return;
    }
    let (owner, provider) = (&run.owner, plan.provider);
    let runs_under = looks::runs_under(inner, owner, provider, plan.account.as_ref()).await;
    let jobs = {
        let mut core = inner.dispatcher.lock();
        core.set_run(&run);
        core.create_run_session(
            &run,
            &session,
            event.as_deref(),
            plan.provider,
            plan.directories,
            &message,
            runs_under.as_ref(),
            Job::Create {
                account: plan.account,
                resume: None,
                fork: None,
                config: plan.config,
                chat: None,
            },
        )
    };
    tokio::spawn(run_session(Arc::downgrade(inner), session, jobs));
}

/// The agent is sent the message of a run. If that has an event, a restart must
/// not send it again.
pub(super) async fn asked<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>, run: &str) {
    let Some(automations) = inner.automations.get() else {
        return;
    };
    if let Err(error) = automations.store.forget_event(run).await {
        tracing::warn!(
            surface = "agent_host",
            action = "automation.start",
            run = last_part(run),
            kind = error.kind(),
            "could not store that a run's agent was asked; if Labby restarts before the run's end is stored, it is asked again"
        );
    }
}

/// Record how a run ended. The caller holds the change lock. Fails for a run
/// that did not start yet and cannot be stored, since that would start after a
/// restart: it goes on waiting.
async fn settle<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    automations: &Automations,
    uri: &str,
    end: RunEnd,
) -> crate::Result<()> {
    let Some(before) = inner.dispatcher.lock().run(uri) else {
        return Ok(());
    };
    let answer = match &end {
        RunEnd::Completed(_, answer) => Some(answer.clone()),
        _ => None,
    };
    let Some(run) = ended(&before, end) else {
        return Ok(());
    };
    let stored = automations.store.put_run_observed(&run).await;
    let settled_durably = matches!(&stored, Ok(true));
    if let Err(error) = stored {
        if before.state.sessions.is_empty() {
            return Err(error);
        }
        // It has ended all the same.
        tracing::warn!(
            surface = "agent_host",
            action = "automation.settle",
            automation = last_part(&run.state.automation),
            run = last_part(uri),
            kind = error.kind(),
            "could not store how a run ended; after a restart it shows as failed, or starts again if its event was still stored"
        );
    }
    automations.waits_no_more(uri);
    log_ended(&run);
    inner.dispatcher.lock().set_run(&run);
    if let Some((answered, answer)) = before.answered.zip(answer) {
        let record = {
            let core = inner.dispatcher.lock();
            core.automation(&run.owner, &run.state.automation)
        };
        let holds = record.is_some_and(|record| {
            !record.is_switched_off(Timestamp::now())
                && record.webhooks().any(|now| *now == answered.trigger)
        });
        match answer {
            Ok(answer) if holds => {
                let call = answered.call.with_answer(&answer);
                webhooks::call(automations, &run, "answered", call);
            }
            Ok(_) => webhooks::withheld(&run, "its webhook was changed while the agent worked"),
            Err(why) => webhooks::withheld(&run, why),
        }
    }
    if settled_durably {
        automations.release_update_run(&run);
    } else {
        automations.retain_uncertain_update_work(&run);
    }
    Ok(())
}

/// A client's action on the catalogue or on a run.
pub(super) async fn dispatch<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    asked: &AutomationAction,
) {
    let (channel, client_seq) = (asked.channel.as_str(), asked.client_seq);
    let Some(automations) = inner.automations.get() else {
        return;
    };
    let _changing = automations.changes.lock().await;
    let (opened, owner) = {
        let mut core = inner.dispatcher.lock();
        let Some(owner) = core.owner_of(conn) else {
            return;
        };
        let Some(opened) = core.open_action(conn, channel, client_seq, &asked.action) else {
            return;
        };
        (opened, owner)
    };
    let origin = (opened.origin.clone(), conn);
    let misplaced = dispatchable::kind_of(channel)
        .and_then(|kind| dispatchable::misplaced(kind, &opened.parsed));
    // An automation that could never run is not accepted.
    let refused = match &opened.parsed {
        _ if misplaced.is_some() => misplaced,
        StateAction::AutomationCreateRequested(_) | StateAction::AutomationUpdateRequested(_) => {
            match automations.gate.admits(&owner).await {
                Admission::Yes => None,
                Admission::No(why) | Admission::Unknown(why) => Some(why),
            }
        }
        _ => None,
    };
    let outcome = match &opened.parsed {
        _ if refused.is_some() => Err(refused.unwrap_or_default()),
        StateAction::AutomationCreateRequested(create) => {
            let record = change(inner, automations, &owner, None, |_, agents| {
                if automation_id_of(&create.resource).is_none() {
                    return Err("resource must be an ahp-automation:/<id> URI".to_owned());
                }
                let definition = create.definition.clone();
                plan(agents, &definition)?;
                let resource = create.resource.clone();
                AutomationRecord::create(owner.clone(), resource, definition, Timestamp::now())
            });
            accept(inner, record.await, &owner, &opened.parsed, origin)
        }
        StateAction::AutomationUpdateRequested(update) => {
            let resource = Some(update.resource.as_str());
            let record = change(inner, automations, &owner, resource, |record, agents| {
                let record = record.ok_or("there is no such automation")?;
                let next = record.update(update.changes.clone(), Timestamp::now())?;
                if update.changes.session.is_some() || update.changes.triggers.is_some() {
                    plan(agents, &next.definition)?;
                }
                Ok(next)
            });
            accept(inner, record.await, &owner, &opened.parsed, origin)
        }
        StateAction::AutomationRemoved(removed) => {
            remove(inner, automations, &owner, &removed.resource, origin).await
        }
        StateAction::AutomationRunCancelRequested(_) => {
            cancel(inner, automations, channel, &opened.parsed, origin).await
        }
        other => Err(format!(
            "{} is not client-dispatchable",
            dispatchable::type_of(other)
        )),
    };
    let about = match &opened.parsed {
        StateAction::AutomationCreateRequested(create) => automation_id_of(&create.resource),
        StateAction::AutomationUpdateRequested(update) => automation_id_of(&update.resource),
        StateAction::AutomationRemoved(removed) => automation_id_of(&removed.resource),
        _ => Some(last_part(channel)),
    };
    // Why it was refused goes to the client: it can repeat what they wrote.
    tracing::info!(
        surface = "agent_host",
        action = "automation.request",
        request = dispatchable::type_of(&opened.parsed),
        about,
        accepted = outcome.is_ok(),
        "a client asked for a change"
    );
    inner
        .dispatcher
        .lock()
        .close_action(conn, channel, client_seq, opened, outcome);
}

/// Store the automation that `make` makes of the one at `resource`.
async fn change<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    automations: &Automations,
    owner: &OwnerId,
    resource: Option<&str>,
    make: impl FnOnce(Option<AutomationRecord>, &[AgentInfo]) -> Result<AutomationRecord, String>,
) -> Result<AutomationRecord, String> {
    let (record, agents) = {
        let core = inner.dispatcher.lock();
        let record = resource.and_then(|resource| core.automation(owner, resource));
        (record, core.agents())
    };
    let next = make(record, &agents)?;
    if resource.is_none() {
        let core = inner.dispatcher.lock();
        if core.automation(owner, &next.resource).is_some() {
            return Err(format!("{} already exists", next.resource));
        }
        if let Some(why) = core.automations_full(owner) {
            return Err(why);
        }
    }
    let stored = automations.store.put_automation(&next).await;
    stored.map_err(|error| format!("the automation could not be saved: {error}"))?;
    Ok(next)
}

/// Confirm a client's request, then show what came of it.
fn accept<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    record: Result<AutomationRecord, String>,
    owner: &OwnerId,
    action: &StateAction,
    origin: (Value, ConnId),
) -> Result<u64, String> {
    let record = record?;
    let mut core = inner.dispatcher.lock();
    let seq = core.commit_catalogue(owner, action, Some(origin));
    core.set_automation(record);
    Ok(seq)
}

/// Delete an automation. Its runs could no longer be stopped then, so they
/// stop now.
async fn remove<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    automations: &Automations,
    owner: &OwnerId,
    resource: &str,
    origin: (Value, ConnId),
) -> Result<u64, String> {
    let deleted = automations.store.delete_automation(owner, resource).await;
    deleted.map_err(|error| format!("the automation could not be removed: {error}"))?;
    let mut core = inner.dispatcher.lock();
    for run in core.active_runs_of(owner, resource) {
        for session in &run.state.sessions {
            core.stop_run(session);
        }
        if let Some(cancelled) = ended(&run, RunEnd::Cancelled) {
            // Removing a queued run without a session is durably final.
            // A session-backed cancellation still has work in flight; its
            // uncertain work stays a blocker until the host retires.
            if run.state.sessions.is_empty() {
                automations.release_update_run(&run);
            } else {
                automations.retain_uncertain_update_work(&run);
            }
            automations.waits_no_more(&run.state.resource);
            log_ended(&cancelled);
            core.set_run(&cancelled);
        }
    }
    Ok(core.remove_automation(owner, resource, origin))
}

async fn cancel<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    automations: &Automations,
    uri: &str,
    action: &StateAction,
    (origin, conn): (Value, ConnId),
) -> Result<u64, String> {
    let run = inner.dispatcher.lock().run(uri);
    let run = run.filter(|run| !run.is_over());
    let run = run.ok_or("the run is already over")?;
    // One that has a session ends with it.
    if run.state.sessions.is_empty() {
        let stopped = settle(inner, automations, uri, RunEnd::Cancelled).await;
        stopped.map_err(|error| format!("the run could not be stopped: {error}"))?;
    }
    let mut core = inner.dispatcher.lock();
    let seq = core.accept_cancel(uri, action.clone(), origin, conn)?;
    for session in &run.state.sessions {
        core.stop_run(session);
    }
    Ok(seq)
}

/// The commands about automations; `None` for any other.
pub(super) async fn command<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    conn: ConnId,
    method: &str,
    raw: &Value,
) -> Option<Result<Value, RpcError>> {
    if !matches!(
        method,
        "runAutomation" | "fetchAutomationRuns" | "listAutomationTriggerDefinitions"
    ) {
        return None;
    }
    let automations = inner.automations.get()?;
    let owner = inner.dispatcher.lock().owner_of(conn)?;
    let channel = match method {
        "listAutomationTriggerDefinitions" => ahp_types::common::ROOT_RESOURCE_URI,
        _ => AUTOMATIONS_URI,
    };
    if raw["channel"] != channel {
        return Some(Err(rpc_error(
            rpc_codes::INVALID_PARAMS,
            format!("{method} goes to {channel}"),
        )));
    }
    Some(match method {
        "runAutomation" => run_automation(inner, automations, &owner, raw).await,
        "fetchAutomationRuns" => params(raw).and_then(|p: FetchAutomationRunsParams| {
            let mut core = inner.dispatcher.lock();
            core.show_more_runs(&owner, &p.automation, p.cursor.as_deref())
                .map(|()| json!({}))
        }),
        // Schedules are not in this list.
        _ => params(raw).and_then(|p: ListAutomationTriggerDefinitionsParams| {
            let agents = inner.dispatcher.lock().agents();
            pick_agent(&agents, p.provider.as_deref())
                .map(|_| json!({"items": [webhook::definition()]}))
        }),
    })
}

async fn run_automation<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    automations: &Automations,
    owner: &OwnerId,
    raw: &Value,
) -> Result<Value, RpcError> {
    let p: RunAutomationParams = params(raw)?;
    if p.request_id.is_empty() || p.request_id.len() > MAX_REQUEST_ID {
        return Err(rpc_error(
            rpc_codes::INVALID_PARAMS,
            format!("requestId must have 1 to {MAX_REQUEST_ID} bytes"),
        ));
    }
    let unsaved = |error: crate::AgentHostError| {
        rpc_error(
            rpc_codes::INTERNAL_ERROR,
            format!("the run could not be saved: {error}"),
        )
    };
    let _changing = automations.changes.lock().await;
    let known = automations
        .store
        .requested_run(owner, &p.automation, &p.request_id);
    if let Some(resource) = known.await.map_err(unsaved)? {
        return Ok(json!({"resource": resource}));
    }
    {
        let core = inner.dispatcher.lock();
        if core.automation(owner, &p.automation).is_none() {
            return Err(rpc_error(
                ahp_codes::NOT_FOUND,
                format!("automation not found: {}", p.automation),
            ));
        }
        let (active, most) = (
            core.requested_runs(owner),
            inner.limits.max_running_sessions,
        );
        if active >= most {
            return Err(rpc_error(
                ahp_codes::CONFLICT,
                format!(
                    "{active} of your runs are waiting or running, the limit; try again when one is over"
                ),
            ));
        }
    }
    let lease = inner.dispatcher.enter_automation_work().ok_or_else(|| {
        rpc_error(
            ahp_codes::CONFLICT,
            "Labby update admission is paused; try again after the update",
        )
    })?;
    let run = new_run(
        owner.clone(),
        p.automation,
        AutomationRunOrigin::Manual(AutomationManualRunOrigin {}),
        Some(p.request_id),
        Timestamp::now(),
    );
    let claim = automations.protect_update_claim(lease);
    automations
        .store
        .claim_run(&run, None)
        .await
        .map_err(unsaved)?;
    log_queued(&run);
    automations.retain_update_run(&run, claim.confirmed());
    let resource = run.state.resource.clone();
    let mut core = inner.dispatcher.lock();
    core.add_run(run, None);
    core.signal(Signal::Wake);
    Ok(json!({"resource": resource}))
}
