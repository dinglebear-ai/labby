//! The automation catalogue of each owner, and the channels of their runs.
//!
//! What `server/automations.rs` stored is put here, and goes out through the
//! `ahp` crate's reducers like every other state. Runs that end with their
//! session's first turn are noticed here and reported back to it.

use ahp::reducers::apply_action_to_automation;
use ahp_types::actions::{
    AutomationRemovedAction, AutomationRunLifecycleChangedAction,
    AutomationRunPrimarySessionChangedAction, AutomationRunSessionSetAction, AutomationSetAction,
};
use ahp_types::state::{
    AutomationEntry, AutomationOperation, AutomationRunLifecycle, AutomationRunSummary,
    AutomationState, AutomationTriggeredRunOrigin, ErrorInfo, Message, ResponsePart, Turn,
    UsageInfo,
};

use super::*;
use crate::host::automations::webhook::Event;
use crate::host::automations::{
    AutomationRecord, MAX_AUTOMATIONS, RUN_HISTORY_LIMIT, RUN_PAGE, RunRecord,
};
use crate::host::dispatchable::AUTOMATIONS_URI;

/// How a run's session ended its work.
#[derive(Debug)]
pub(in crate::host) enum RunEnd {
    /// With what the agent said last, or why that cannot be sent to anyone.
    Completed(Option<UsageInfo>, Result<String, &'static str>),
    Failed(Box<ErrorInfo>),
    Cancelled,
}

/// What the scheduler is woken for.
#[derive(Debug)]
pub(in crate::host) enum Signal {
    Wake,
    Ended { run: String, end: RunEnd },
}

/// Where an event's conversation is.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::host) enum Conversation {
    /// It has no session, or none that can go on.
    New,
    /// Its session waits for the next message. `running` says whether its
    /// agent does too.
    Open { session: String, running: bool },
    /// Something in it is not over.
    Busy,
}

struct Held {
    record: AutomationRecord,
    /// The record's [`AutomationRecord::next_run_at`].
    next: Option<jiff::Timestamp>,
    /// Its runs, oldest first.
    runs: Vec<String>,
    /// How many ended runs its entry shows.
    shown: usize,
}

struct RunEntry {
    inc: u64,
    subs: HashSet<ConnId>,
    run: RunRecord,
}

struct Waiting {
    run: String,
    /// The queued message that its turn starts with.
    message: String,
    /// Somebody wrote to the agent while it worked, so what it says last may
    /// be meant for them.
    joined: bool,
}

#[derive(Default)]
pub(super) struct Automations {
    /// `None` until the host runs automations.
    signals: Option<mpsc::UnboundedSender<Signal>>,
    /// Every owner's; each is sent its own owner's catalogue only.
    subs: HashSet<ConnId>,
    held: Vec<Held>,
    catalogues: HashMap<OwnerId, AutomationState>,
    runs: HashMap<String, RunEntry>,
    /// For each session, the run that waits for a turn of it.
    waiting: HashMap<String, Waiting>,
}

/// Each owner's catalogue has the same URI, so the replay ring keeps it under
/// this.
pub(super) fn ring_key(owner: &OwnerId, uri: &str) -> String {
    if uri == AUTOMATIONS_URI {
        format!("{uri}\u{0}{}", owner.as_str())
    } else {
        uri.to_owned()
    }
}

fn created_at(lifecycle: &AutomationRunLifecycle) -> jiff::Timestamp {
    let at = match lifecycle {
        AutomationRunLifecycle::Pending(run) => &run.created_at,
        AutomationRunLifecycle::Running(run) => &run.created_at,
        AutomationRunLifecycle::Completed(run) => &run.created_at,
        AutomationRunLifecycle::Failed(run) => &run.created_at,
        AutomationRunLifecycle::Cancelled(run) => &run.created_at,
    };
    at.parse().unwrap_or_default()
}

/// How long a session made for a run keeps its agent when nobody watches it.
const RUN_IDLE: Duration = Duration::from_secs(30);
/// The same when more events of its conversation may come: an agent that still
/// runs answers them sooner.
const CONVERSATION_IDLE: Duration = Duration::from_mins(5);

impl Core {
    pub(in crate::host) fn start_automations(
        &mut self,
        records: Vec<AutomationRecord>,
        runs: Vec<RunRecord>,
        signals: mpsc::UnboundedSender<Signal>,
    ) {
        self.automations.signals = Some(signals);
        for record in records {
            self.hold(record);
        }
        for run in runs {
            self.hold_run(run);
        }
        for at in 0..self.automations.held.len() {
            let entry = self.automation_entry(at);
            let owner = self.automations.held[at].record.owner.clone();
            self.catalogue(&owner).entries.push(entry);
        }
    }

    pub(super) const fn runs_automations(&self) -> bool {
        self.automations.signals.is_some()
    }

    pub(in crate::host) fn signal(&self, signal: Signal) {
        if let Some(signals) = &self.automations.signals {
            drop(signals.send(signal));
        }
    }

    pub(super) fn catalogue(&mut self, owner: &OwnerId) -> &mut AutomationState {
        self.automations
            .catalogues
            .entry(owner.clone())
            .or_insert_with(|| AutomationState {
                entries: Vec::new(),
                meta: None,
            })
    }

    pub(super) const fn catalogue_subs(&mut self) -> &mut HashSet<ConnId> {
        &mut self.automations.subs
    }

    pub(super) fn run_subs(&mut self, uri: &str) -> Option<&mut HashSet<ConnId>> {
        self.automations.runs.get_mut(uri).map(|run| &mut run.subs)
    }

    pub(super) fn run_subscribers(&self, uri: &str) -> Vec<ConnId> {
        let run = self.automations.runs.get(uri);
        run.map(|run| run.subs.iter().copied().collect())
            .unwrap_or_default()
    }

    /// A run's owner, incarnation and state.
    pub(super) fn run_entry(&self, uri: &str) -> Option<(&OwnerId, u64, &AutomationRunState)> {
        let entry = self.automations.runs.get(uri)?;
        Some((&entry.run.owner, entry.inc, &entry.run.state))
    }

    pub(super) fn run_state_mut(&mut self, uri: &str) -> Option<&mut AutomationRunState> {
        let entry = self.automations.runs.get_mut(uri)?;
        Some(&mut entry.run.state)
    }

    fn position(&self, owner: &OwnerId, resource: &str) -> Option<usize> {
        self.automations
            .held
            .iter()
            .position(|held| held.record.owner == *owner && held.record.resource == resource)
    }

    pub(in crate::host) fn automation(
        &self,
        owner: &OwnerId,
        resource: &str,
    ) -> Option<AutomationRecord> {
        let at = self.position(owner, resource)?;
        Some(self.automations.held[at].record.clone())
    }

    /// Why the owner can have no more automations.
    pub(in crate::host) fn automations_full(&self, owner: &OwnerId) -> Option<String> {
        let held = self.automations.held.iter();
        let count = held.filter(|held| held.record.owner == *owner).count();
        (count >= MAX_AUTOMATIONS).then(|| {
            format!("you have {count} automations, the most there can be; remove one first")
        })
    }

    /// The automations with something due, and whether a run one of their
    /// triggers started is not over yet.
    pub(in crate::host) fn due_automations(
        &self,
        now: jiff::Timestamp,
    ) -> Vec<(AutomationRecord, bool)> {
        let runs = &self.automations.runs;
        self.automations
            .held
            .iter()
            .filter(|held| held.record.is_due(held.next, now))
            .map(|held| {
                let busy = held.runs.iter().filter_map(|uri| runs.get(uri));
                let busy = busy.map(|entry| &entry.run).any(|run| {
                    let scheduled = |o: &AutomationTriggeredRunOrigin| o.scheduled_for.is_some();
                    run.trigger().is_some_and(scheduled) && !run.is_over()
                });
                (held.record.clone(), busy)
            })
            .collect()
    }

    pub(in crate::host) fn run(&self, uri: &str) -> Option<RunRecord> {
        let entry = self.automations.runs.get(uri)?;
        Some(entry.run.clone())
    }

    /// The runs yet to start, oldest first.
    pub(in crate::host) fn pending_runs(&self) -> Vec<RunRecord> {
        let mut pending: Vec<(u64, RunRecord)> = self
            .automations
            .runs
            .values()
            .filter_map(|entry| match &entry.run.state.lifecycle {
                AutomationRunLifecycle::Pending(_) => Some((entry.inc, entry.run.clone())),
                _ => None,
            })
            .collect();
        pending.sort_by_key(|(at, _)| *at);
        pending.into_iter().map(|(_, run)| run).collect()
    }

    /// The runs the owner asked for that are not over.
    pub(in crate::host) fn requested_runs(&self, owner: &OwnerId) -> usize {
        let runs = self.automations.runs.values();
        runs.map(|entry| &entry.run)
            .filter(|run| run.owner == *owner && run.trigger().is_none() && !run.is_over())
            .count()
    }

    /// How many runs a webhook trigger made in the last hour, and how many of
    /// its automation's are not over. When the automation had so many that some
    /// may be forgotten, all of them count.
    pub(in crate::host) fn event_runs(
        &self,
        owner: &OwnerId,
        automation: &str,
        trigger: &str,
        now: jiff::Timestamp,
    ) -> (usize, usize) {
        let held = self.position(owner, automation).into_iter();
        let uris = held.flat_map(|at| &self.automations.held[at].runs);
        let runs = uris.filter_map(|uri| Some(&self.automations.runs.get(uri)?.run));
        let hour = jiff::SignedDuration::from_hours(1);
        let (mut lately, mut all, mut active) = (0, 0, 0);
        for run in runs {
            active += usize::from(!run.is_over());
            let own = run
                .trigger()
                .is_some_and(|origin| origin.trigger_id == trigger);
            let at = created_at(&run.state.lifecycle);
            let late = now.duration_since(at) < hour;
            all += usize::from(late);
            lately += usize::from(own && late);
        }
        if all >= RUN_HISTORY_LIMIT {
            lately = all;
        }
        (lately, active)
    }

    /// Where the conversation of a run that is about to start is. Its runs go
    /// one at a time, in the order their events came.
    pub(in crate::host) fn conversation_of(
        &self,
        run: &RunRecord,
        conversation: &str,
    ) -> Conversation {
        let automation = &run.state.automation;
        let held = self.position(&run.owner, automation);
        let held = held
            .into_iter()
            .flat_map(|at| &self.automations.held[at].runs);
        // Those that came before it.
        let mut before = held
            .take_while(|uri| **uri != run.state.resource)
            .filter_map(|uri| self.automations.runs.get(uri));
        if before.any(|other| {
            let event = other.run.event.as_ref();
            event.is_some_and(|event| event.conversation.as_deref() == Some(conversation))
        }) {
            return Conversation::Busy;
        }
        let sessions = self.sessions.iter().filter(|(_, entry)| {
            let made_for = entry.extras.automation.as_ref();
            entry.owner == run.owner
                && entry.extras.conversation.as_deref() == Some(conversation)
                && made_for.is_some_and(|made| made.automation == *automation)
                // One a person put away stays so.
                && !entry.extras.archived
                && entry.state.lifecycle != SessionLifecycle::Failed
        });
        let newest = sessions.max_by_key(|(_, entry)| entry.created_at.clone());
        let Some((uri, entry)) = newest else {
            return Conversation::New;
        };
        let chat = entry.state.default_chat.as_ref();
        let Some(chat) = chat.and_then(|chat| self.chats.get(chat)) else {
            return Conversation::New;
        };
        let failed = chat.state.turns.last();
        let failed = failed.is_some_and(|turn| turn.state == ahp_types::state::TurnState::Error);
        if failed && !entry.attached {
            // Its agent may not be able to open it again, as when its history
            // was cleaned up, and every later event would fail the same way.
            return Conversation::New;
        }
        let queued = chat.state.queued_messages.iter().flatten().next();
        if self.automations.waiting.contains_key(uri)
            || entry.state.lifecycle != SessionLifecycle::Ready
            || entry.deleting
            || entry.rewinding
            || chat.state.active_turn.is_some()
            // What a person left there does not hold up the next event.
            || (queued.is_some() && !chat.held)
        {
            return Conversation::Busy;
        }
        Conversation::Open {
            session: uri.clone(),
            running: entry.attached,
        }
    }

    /// Whether Labby is stopping, so that what waits is for its next start.
    pub(in crate::host) const fn is_ending(&self) -> bool {
        self.ending
    }

    /// Whether another agent can start, `starting` being about to. Triggers
    /// leave half of the room to people.
    pub(in crate::host) fn has_room(&self, starting: usize, triggered: bool) -> bool {
        let creating = |entry: &&SessionEntry| {
            !entry.attached && entry.state.lifecycle == SessionLifecycle::Creating
        };
        let new = self.sessions.values().filter(creating).count();
        let most = self.limits.max_running_sessions;
        let automatic = || {
            let sessions = self.sessions.values();
            sessions
                .filter(|entry| entry.extras.automation.is_some())
                .filter(|entry| entry.attached || creating(entry))
                .count()
        };
        // One that is starting counts twice for a moment, which only makes the
        // next one wait. Too few would make it fail.
        self.attached_count() + new + starting < most
            && (!triggered || automatic() < (most / 2).max(1))
    }

    fn hold(&mut self, record: AutomationRecord) -> usize {
        let next = record.next_run_at();
        if let Some(at) = self.position(&record.owner, &record.resource) {
            self.automations.held[at].record = record;
            self.automations.held[at].next = next;
            return at;
        }
        self.automations.held.push(Held {
            record,
            next,
            runs: Vec::new(),
            shown: RUN_PAGE,
        });
        self.automations.held.len() - 1
    }

    fn hold_run(&mut self, run: RunRecord) -> Option<usize> {
        let at = self.position(&run.owner, &run.state.automation)?;
        let uri = run.state.resource.clone();
        self.automations.held[at].runs.push(uri.clone());
        let inc = self.next_inc();
        let subs = HashSet::new();
        self.automations
            .runs
            .insert(uri, RunEntry { inc, subs, run });
        Some(at)
    }

    fn automation_entry(&self, at: usize) -> AutomationEntry {
        let held = &self.automations.held[at];
        let record = &held.record;
        let mut ended = 0;
        let mut runs = Vec::new();
        for uri in held.runs.iter().rev() {
            let Some(entry) = self.automations.runs.get(uri) else {
                continue;
            };
            if entry.run.is_over() {
                ended += 1;
                if ended > held.shown {
                    continue;
                }
            }
            let state = &entry.run.state;
            runs.push(AutomationRunSummary {
                resource: state.resource.clone(),
                automation: state.automation.clone(),
                origin: state.origin.clone(),
                lifecycle: state.lifecycle.clone(),
                primary_session: state.primary_session.clone(),
                session_count: i64::try_from(state.sessions.len()).unwrap_or(i64::MAX),
                meta: None,
            });
        }
        AutomationEntry {
            resource: record.resource.clone(),
            definition: record.definition.clone(),
            next_run_at: held.next.map(|at| at.to_string()),
            run_count: record.run_count,
            runs,
            runs_next_cursor: (ended > held.shown).then(|| held.shown.to_string()),
            operations: vec![
                AutomationOperation::Update,
                AutomationOperation::Remove,
                AutomationOperation::Run,
            ],
            customizations: None,
            created_at: record.created_at.clone(),
            modified_at: record.modified_at.clone(),
            meta: None,
        }
    }

    /// Apply an action to an owner's catalogue and send it to them. An
    /// `origin` comes with the connection it came from.
    pub(in crate::host) fn commit_catalogue(
        &mut self,
        owner: &OwnerId,
        action: &StateAction,
        origin: Option<(Value, ConnId)>,
    ) -> u64 {
        // A client's request changes nothing by itself.
        apply_action_to_automation(self.catalogue(owner), action);
        let (origin, from) = origin.unzip();
        let key = ring_key(owner, AUTOMATIONS_URI);
        let envelope = self.stamp(&key, AUTOMATIONS_URI, to_value(action), origin);
        let message = Arc::new(notification("action", envelope));
        let subscribers = self.automations.subs.iter().copied();
        let mut subscribers: Vec<ConnId> = subscribers
            .filter(|conn| self.conns.get(conn).is_some_and(|c| c.owner == *owner))
            .collect();
        subscribers.extend(from.filter(|from| !subscribers.contains(from)));
        for conn in subscribers {
            self.send_on(conn, AUTOMATIONS_URI, Arc::clone(&message), None);
        }
        self.seq
    }

    fn publish_automation(&mut self, at: usize) {
        let automation = self.automation_entry(at);
        let owner = self.automations.held[at].record.owner.clone();
        let set = StateAction::AutomationSet(Box::new(AutomationSetAction { automation }));
        self.commit_catalogue(&owner, &set, None);
    }

    /// Show an automation as it was just stored.
    pub(in crate::host) fn set_automation(&mut self, record: AutomationRecord) {
        let at = self.hold(record);
        self.publish_automation(at);
    }

    /// Show a run that was just stored, and its automation as that left it.
    pub(in crate::host) fn add_run(&mut self, run: RunRecord, record: Option<AutomationRecord>) {
        if let Some(record) = record {
            self.hold(record);
        }
        if let Some(at) = self.hold_run(run) {
            self.publish_automation(at);
        }
    }

    /// Show where a run is now: on its own channel, then in its automation.
    pub(in crate::host) fn set_run(&mut self, next: &RunRecord) {
        let uri = &next.state.resource;
        let pending = matches!(next.state.lifecycle, AutomationRunLifecycle::Pending(_));
        if let Some(entry) = self.automations.runs.get_mut(uri).filter(|_| !pending) {
            entry.run.event = None;
            entry.run.answered = next.answered.clone();
        }
        for session in &next.state.sessions {
            let set = AutomationRunSessionSetAction {
                session: session.clone(),
            };
            self.commit_internal(uri, StateAction::AutomationRunSessionSet(set));
        }
        let Some((_, _, now)) = self.run_entry(uri) else {
            return;
        };
        let lifecycle = now.lifecycle != next.state.lifecycle;
        if now.primary_session != next.state.primary_session {
            let primary_session = next.state.primary_session.clone();
            self.commit_internal(
                uri,
                StateAction::AutomationRunPrimarySessionChanged(
                    AutomationRunPrimarySessionChangedAction { primary_session },
                ),
            );
        }
        if lifecycle {
            let lifecycle = next.state.lifecycle.clone();
            self.commit_internal(
                uri,
                StateAction::AutomationRunLifecycleChanged(Box::new(
                    AutomationRunLifecycleChangedAction { lifecycle },
                )),
            );
        }
        if let Some(at) = self.position(&next.owner, &next.state.automation) {
            self.forget_old_runs(at);
            self.publish_automation(at);
        }
    }

    /// The store forgets the same ones.
    fn forget_old_runs(&mut self, at: usize) {
        let runs = &self.automations.runs;
        let over = |uri: &&String| runs.get(*uri).is_none_or(|entry| entry.run.is_over());
        let ended = self.automations.held[at].runs.iter().filter(over);
        let ended: Vec<String> = ended.cloned().collect();
        let old = ended.len().saturating_sub(RUN_HISTORY_LIMIT);
        for uri in &ended[..old] {
            self.drop_run(uri);
        }
        self.automations.held[at]
            .runs
            .retain(|uri| !ended[..old].contains(uri));
    }

    fn drop_run(&mut self, uri: &str) {
        self.automations.waiting.retain(|_, waits| waits.run != uri);
        for conn in self
            .automations
            .runs
            .remove(uri)
            .into_iter()
            .flat_map(|run| run.subs)
        {
            if let Some(c) = self.conns.get_mut(&conn) {
                c.subs.remove(uri);
            }
        }
    }

    /// The runs of an automation that are not over.
    pub(in crate::host) fn active_runs_of(
        &self,
        owner: &OwnerId,
        resource: &str,
    ) -> Vec<RunRecord> {
        let held = self.position(owner, resource);
        let runs = held
            .into_iter()
            .flat_map(|at| &self.automations.held[at].runs);
        runs.filter_map(|uri| self.run(uri))
            .filter(|run| !run.is_over())
            .collect()
    }

    /// Remove an automation that was just deleted, for the client that asked.
    pub(in crate::host) fn remove_automation(
        &mut self,
        owner: &OwnerId,
        resource: &str,
        origin: (Value, ConnId),
    ) -> u64 {
        let removed = StateAction::AutomationRemoved(AutomationRemovedAction {
            resource: resource.to_owned(),
        });
        let seq = self.commit_catalogue(owner, &removed, Some(origin));
        if let Some(at) = self.position(owner, resource) {
            for uri in self.automations.held.remove(at).runs {
                self.drop_run(&uri);
            }
        }
        seq
    }

    /// Show the page of ended runs after the ones `cursor` names, or after the
    /// ones shown now.
    pub(in crate::host) fn show_more_runs(
        &mut self,
        owner: &OwnerId,
        resource: &str,
        cursor: Option<&str>,
    ) -> Result<(), RpcError> {
        let at = self
            .position(owner, resource)
            .ok_or_else(|| not_found(resource))?;
        let shown = self.automations.held[at].shown;
        let more = self.automation_entry(at).runs_next_cursor.is_some();
        let after = match cursor {
            None => shown,
            Some(cursor) => (RUN_PAGE..=shown)
                .step_by(RUN_PAGE)
                .find(|after| (*after < shown || more) && after.to_string() == cursor)
                .ok_or_else(|| {
                    rpc_error(
                        rpc_codes::INVALID_PARAMS,
                        format!("unknown cursor {cursor:?}"),
                    )
                })?,
        };
        // Another client may have fetched this page already.
        if more && after == shown {
            self.automations.held[at].shown += RUN_PAGE;
            self.publish_automation(at);
        }
        Ok(())
    }

    /// Start the session of a run, which `message` opens once it is ready.
    pub(in crate::host) fn create_run_session(
        &mut self,
        run: &RunRecord,
        uri: &str,
        event: Option<&Event>,
        provider: ProviderKind,
        working_directories: Vec<String>,
        message: &Message,
        runs_under: Option<&AccountId>,
        job: Job,
    ) -> mpsc::UnboundedReceiver<Box<Job>> {
        let extras = SessionExtras {
            conversation: event.and_then(|event| event.conversation.clone()),
            read_only: event.is_some_and(|event| event.read_only),
            automation: Some(ahp_types::state::AutomationSessionOrigin {
                automation: run.state.automation.clone(),
                run: run.state.resource.clone(),
            }),
            ..SessionExtras::default()
        };
        let owner = run.owner.clone();
        let jobs = self.open_session(
            owner,
            uri,
            provider,
            working_directories,
            None,
            extras,
            runs_under,
            job,
        );
        self.queue_for_run(run, uri, message);
        jobs
    }

    /// Go on with the session of a run's conversation.
    pub(in crate::host) fn continue_run_session(
        &mut self,
        run: &RunRecord,
        uri: &str,
        message: &Message,
    ) {
        let Some(chat) = self.default_chat(uri) else {
            return;
        };
        self.queue_for_run(run, uri, message);
        self.consume_queued(&chat);
    }

    fn queue_for_run(&mut self, run: &RunRecord, uri: &str, message: &Message) {
        let id = uuid::Uuid::new_v4().to_string();
        let waits = Waiting {
            run: run.state.resource.clone(),
            message: id.clone(),
            joined: false,
        };
        self.automations.waiting.insert(uri.to_owned(), waits);
        if let Some(chat) = self.default_chat(uri) {
            self.commit_internal(
                &chat,
                action(json!({
                    "type": "chat/pendingMessageSet",
                    "kind": "queued",
                    "id": id,
                    "message": to_value(message),
                })),
            );
        }
    }

    pub(super) fn default_chat(&self, session: &str) -> Option<String> {
        self.sessions.get(session)?.state.default_chat.clone()
    }

    /// Have the session of a run stop what the run asked of it.
    pub(in crate::host) fn stop_run(&mut self, session: &str) {
        let Some(waits) = self.automations.waiting.get(session) else {
            return;
        };
        let id = waits.message.clone();
        let queued = self.is_queued(session);
        let chat = self.default_chat(session);
        let Some((uri, chat)) = chat.and_then(|uri| Some((uri.clone(), self.chats.get(&uri)?)))
        else {
            return;
        };
        if let Some(turn) = chat.state.active_turn.as_ref().filter(|_| !queued) {
            let cancelled = action(json!({
                "type": "chat/turnCancelled",
                "turnId": turn.id,
                "duration": chat.elapsed_ms(),
            }));
            // Its end is noticed like any other.
            self.commit_internal(&uri, cancelled);
            return;
        }
        if queued {
            self.commit_internal(
                &uri,
                action(json!({"type": "chat/pendingMessageRemoved", "kind": "queued", "id": id})),
            );
        }
        self.run_ended(session, RunEnd::Cancelled);
    }

    /// The message of the run that a session waits for.
    pub(super) fn queued_for_run(&self, session: &str) -> Option<&str> {
        let waits = self.automations.waiting.get(session)?;
        Some(&waits.message)
    }

    /// Whether the message of the run a session waits for has had no turn yet.
    pub(super) fn is_queued(&self, session: &str) -> bool {
        let waits = self.automations.waiting.get(session);
        let chat = self.default_chat(session);
        let chat = chat.and_then(|chat| self.chats.get(&chat));
        waits.zip(chat).is_some_and(|(waits, chat)| {
            let mut queued = chat.state.queued_messages.iter().flatten();
            queued.any(|message| message.id == waits.message)
        })
    }

    /// The run whose message the agent of `session` is sent, while its turn goes on.
    pub(super) fn run_asked(&self, session: &str) -> Option<String> {
        let waits = self.automations.waiting.get(session)?;
        let chat = self.chats.get(&self.default_chat(session)?)?;
        let its = !self.is_queued(session) && chat.state.active_turn.is_some();
        its.then(|| waits.run.clone())
    }

    pub(super) fn run_ended(&mut self, session: &str, end: RunEnd) {
        if let Some(Waiting { run, .. }) = self.automations.waiting.remove(session) {
            self.signal(Signal::Ended { run, end });
        }
    }

    /// Whether an action on a session, or on its default chat, ends the run it
    /// was made for.
    pub(super) fn notice_run_end(&mut self, channel: &str, action: &StateAction, source: Source) {
        let Some(session) = self.session_of(channel) else {
            return;
        };
        if !self.automations.waiting.contains_key(&session) {
            return;
        }
        let removed = |id: &str| {
            let waits = self.automations.waiting.get(&session);
            waits.is_some_and(|waits| waits.message == id)
        };
        let end = match action {
            StateAction::SessionCreationFailed(failed) => {
                RunEnd::Failed(Box::new(failed.error.clone()))
            }
            // The turn of a person who was faster.
            _ if self.is_queued(&session) => return,
            // Also a question that a subagent asked.
            StateAction::ChatInputCompleted(_) if source == Source::Client => {
                if let Some(waits) = self.automations.waiting.get_mut(&session) {
                    waits.joined = true;
                }
                return;
            }
            // A subagent's chat does not end it.
            _ if self.default_chat(&session).as_deref() != Some(channel) => return,
            StateAction::ChatTurnStarted(_) => {
                let chat = self.chats.get(channel);
                // The agent gets this along with the run's message.
                let steered =
                    chat.is_some_and(|chat| chat.state.steering_message.is_some() && !chat.held);
                if let Some(waits) = self.automations.waiting.get_mut(&session) {
                    waits.joined |= steered;
                }
                return;
            }
            StateAction::ChatPendingMessageSet(set)
                if set.kind == ahp_types::state::PendingMessageKind::Steering =>
            {
                if let Some(waits) = self.automations.waiting.get_mut(&session) {
                    waits.joined = true;
                }
                return;
            }
            // Its prompt goes on in the next turn.
            StateAction::ChatTurnComplete(done) if is_steered(done.meta.as_ref()) => return,
            StateAction::ChatTurnComplete(_) => {
                let turns = self.chats.get(channel).map(|chat| &chat.state.turns);
                let turn = turns.and_then(|turns| turns.last());
                let usage = turn.and_then(|turn| turn.usage.clone());
                let waits = self.automations.waiting.get(&session);
                let answer = match turn.map(answer_of) {
                    _ if waits.is_some_and(|waits| waits.joined) => Err(
                        "somebody wrote to the agent while it worked, so its answer may be for them",
                    ),
                    Some(answer) if !answer.is_empty() => Ok(answer),
                    _ => Err("the agent said nothing after its last tool call"),
                };
                RunEnd::Completed(usage, answer)
            }
            StateAction::ChatTurnCancelled(_) => RunEnd::Cancelled,
            StateAction::ChatError(failed) => RunEnd::Failed(Box::new(failed.part.error.clone())),
            // Someone took its message out before the turn began.
            StateAction::ChatPendingMessageRemoved(gone)
                if source == Source::Client && removed(&gone.id) =>
            {
                RunEnd::Cancelled
            }
            _ => return,
        };
        self.run_ended(&session, end);
    }

    /// Whether a session was started for a run.
    pub(in crate::host) fn is_for_run(&self, uri: &str) -> bool {
        let entry = self.sessions.get(uri);
        entry.is_some_and(|entry| entry.extras.automation.is_some())
    }

    /// How long a session's agent stays with nobody watching. One made for a
    /// run stops soon after it, or frequent runs would take every slot.
    pub(in crate::host) fn idle_timeout_of(&self, uri: &str) -> Duration {
        let timeout = self.limits.idle_timeout;
        let entry = self.sessions.get(uri).filter(|entry| entry.reopens);
        match entry.map(|entry| &entry.extras) {
            Some(extras) if extras.conversation.is_some() => timeout.min(CONVERSATION_IDLE),
            Some(extras) if extras.automation.is_some() => timeout.min(RUN_IDLE),
            _ => timeout,
        }
    }
}

/// What the agent said after the last tool it used: before that it tells what
/// it is about to do.
fn answer_of(turn: &Turn) -> String {
    let parts = turn.response_parts.iter().rev();
    let last = parts.take_while(|part| !matches!(part, ResponsePart::ToolCall(_)));
    let mut said: Vec<&str> = last
        .filter_map(|part| match part {
            ResponsePart::Markdown(part) => Some(part.content.as_str()),
            _ => None,
        })
        .collect();
    said.reverse();
    said.concat().trim().to_owned()
}

#[cfg(test)]
impl Core {
    pub(super) fn seed_run_for_test(
        &mut self,
        uri: &str,
        owner: OwnerId,
        state: AutomationRunState,
    ) {
        let run = RunRecord {
            owner,
            request_id: None,
            state,
            event: None,
            answered: None,
        };
        let entry = RunEntry {
            inc: 1,
            subs: HashSet::new(),
            run,
        };
        self.automations.runs.insert(uri.to_owned(), entry);
    }

    /// A run of a session's conversation sends it `text`.
    pub(in crate::host) fn continue_run_for_test(&mut self, uri: &str, text: &str) {
        let now = jiff::Timestamp::now();
        let state = json!({"resource": "ahp-automation-run:/r", "automation": "ahp-automation:/a",
            "origin": {"kind": "trigger", "triggerId": "w"},
            "lifecycle": {"status": "running", "createdAt": now, "startedAt": now},
            "sessions": [uri], "artifacts": []});
        let run = RunRecord {
            owner: self.sessions[uri].owner.clone(),
            request_id: None,
            state: serde_json::from_value(state).unwrap(),
            event: None,
            answered: None,
        };
        let message = json!({"text": text, "origin": {"kind": "automation"}});
        let message = serde_json::from_value(message).unwrap();
        self.continue_run_session(&run, uri, &message);
    }

    pub(in crate::host) fn catalogue_for_test(&mut self, owner: &str) -> AutomationState {
        self.catalogue(&OwnerId::new(owner)).clone()
    }
}
