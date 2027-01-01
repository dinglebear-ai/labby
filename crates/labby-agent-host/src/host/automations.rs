//! Automations: definitions the host runs on a schedule or when asked, and
//! the rules for when one is due. AHP 1.1's automations guide is the contract.
//!
//! Nothing here waits or stores. `server/automations.rs` runs them,
//! `state/automations.rs` holds and publishes them, and
//! `store/automations.rs` keeps them.

pub(super) mod cron;
#[cfg(test)]
mod tests;
pub(crate) mod webhook;

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ahp_types::state::{
    AutomationDefinition, AutomationDefinitionPatch, AutomationDisableCondition,
    AutomationEventTrigger, AutomationMisfirePolicy, AutomationPendingRunLifecycle,
    AutomationRunLifecycle, AutomationRunOrigin, AutomationRunState, AutomationSchedule,
    AutomationTrigger, AutomationTriggeredRunOrigin, MessageKind,
};
use jiff::{SignedDuration, Timestamp};

use crate::OwnerId;
use cron::Cron;

/// Terminal runs kept for each automation, advertised as `runHistoryLimit`.
pub(crate) const RUN_HISTORY_LIMIT: usize = 100;
/// Terminal runs an entry shows before a client fetches more.
pub(super) const RUN_PAGE: usize = 25;
/// Most automations one owner can have.
pub(super) const MAX_AUTOMATIONS: usize = 100;
/// Most triggers in one automation.
const MAX_TRIGGERS: usize = 50;
/// Largest definition. Every change sends the whole of it to every client.
const MAX_DEFINITION_BYTES: usize = 32 << 10;
/// An occurrence this late was missed.
const LATE: SignedDuration = SignedDuration::from_secs(60);

/// Whether an owner may still have agents started for them, and what is done
/// for them besides. A connection proves the first; an automation runs without
/// one.
pub trait OwnerGate: Send + Sync {
    fn admits<'a>(
        &'a self,
        owner: &'a OwnerId,
    ) -> Pin<Box<dyn Future<Output = Admission> + Send + 'a>>;

    /// Call an MCP tool, named `upstream::tool`, with the owner's access, for a
    /// webhook of theirs. `Err` says why it failed, without what was sent or
    /// returned.
    fn call<'a>(
        &'a self,
        owner: &'a OwnerId,
        tool: &'a str,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
}

/// An [`OwnerGate`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// They may.
    Yes,
    /// They may not, and why.
    No(String),
    /// It cannot tell now, and why. A run then waits.
    Unknown(String),
}

/// One automation as it is stored.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AutomationRecord {
    pub(crate) owner: OwnerId,
    /// Its `ahp-automation:` URI, chosen by a client. Another owner can have
    /// the same.
    pub(crate) resource: String,
    pub(crate) definition: AutomationDefinition,
    pub(crate) run_count: Option<i64>,
    /// For each trigger, the time up to which its occurrences are dealt with.
    pub(crate) considered: BTreeMap<String, Timestamp>,
    pub(crate) created_at: String,
    pub(crate) modified_at: String,
}

/// One run as it is stored.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RunRecord {
    pub(crate) owner: OwnerId,
    /// The client's key for a run it asked for.
    pub(crate) request_id: Option<String>,
    pub(crate) state: AutomationRunState,
    /// The event it was made of, until it starts.
    pub(crate) event: Option<Arc<webhook::Event>>,
    /// What to call with its answer. Not stored: a run that a restart cuts off
    /// has none.
    pub(crate) answered: Option<Answered>,
}

/// What a webhook's run calls with its answer, and the trigger that says so.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Answered {
    pub(crate) trigger: AutomationEventTrigger,
    pub(crate) call: webhook::Call,
}

impl RunRecord {
    pub(crate) fn is_over(&self) -> bool {
        is_over(&self.state.lifecycle)
    }

    /// Have one that was starting wait for its start again.
    pub(crate) fn wait_again(&mut self) -> bool {
        let AutomationRunLifecycle::Running(running) = &self.state.lifecycle else {
            return false;
        };
        self.state.lifecycle = AutomationRunLifecycle::Pending(AutomationPendingRunLifecycle {
            created_at: running.created_at.clone(),
        });
        self.state.sessions.clear();
        self.state.primary_session = None;
        true
    }

    pub(crate) const fn trigger(&self) -> Option<&AutomationTriggeredRunOrigin> {
        match &self.state.origin {
            AutomationRunOrigin::Trigger(origin) => Some(origin),
            AutomationRunOrigin::Manual(_) => None,
        }
    }
}

pub(crate) const fn is_over(lifecycle: &AutomationRunLifecycle) -> bool {
    !matches!(
        lifecycle,
        AutomationRunLifecycle::Pending(_) | AutomationRunLifecycle::Running(_)
    )
}

fn schedule_of(schedule: &AutomationSchedule) -> Result<Cron, String> {
    Cron::parse(&schedule.expression, &schedule.time_zone)
}

/// The webhook triggers of a definition.
pub(crate) fn webhooks_of(
    definition: &AutomationDefinition,
) -> impl Iterator<Item = &AutomationEventTrigger> {
    let triggers = definition.triggers.iter();
    triggers.filter_map(|trigger| match trigger {
        AutomationTrigger::Event(trigger) if trigger.r#type == webhook::WEBHOOK => Some(trigger),
        _ => None,
    })
}

fn after_runs(definition: &AutomationDefinition) -> Option<i64> {
    definition
        .disable_conditions
        .iter()
        .flatten()
        .find_map(|condition| match condition {
            AutomationDisableCondition::AfterRuns(after) => Some(after.max),
            AutomationDisableCondition::AfterDate(_) => None,
        })
}

fn after_date(definition: &AutomationDefinition) -> Option<Timestamp> {
    definition
        .disable_conditions
        .iter()
        .flatten()
        .find_map(|condition| match condition {
            AutomationDisableCondition::AfterDate(after) => after.date.parse().ok(),
            AutomationDisableCondition::AfterRuns(_) => None,
        })
}

/// Refuse a definition this host cannot run as written.
fn check(definition: &AutomationDefinition) -> Result<(), String> {
    let size = serde_json::to_vec(definition).map_or(usize::MAX, |json| json.len());
    if size > MAX_DEFINITION_BYTES {
        return Err(format!(
            "a definition can have at most {MAX_DEFINITION_BYTES} bytes, not {size}"
        ));
    }
    let message = &definition.message;
    if message.origin.kind != MessageKind::Automation {
        return Err("the message's origin kind must be \"automation\"".to_owned());
    }
    if message.text.is_empty() && message.attachments.iter().flatten().next().is_none() {
        return Err("the message is empty".to_owned());
    }
    let mut attached = message.attachments.iter().flatten();
    if attached.any(|one| matches!(one, ahp_types::state::MessageAttachment::Chat(_))) {
        return Err("an automation's message cannot attach a chat".to_owned());
    }
    let session = &definition.session;
    if session.model.is_some() || message.model.is_some() {
        return Err(
            "this host picks no model for an automation; name one in session.config instead"
                .to_owned(),
        );
    }
    if session.agent.is_some() || message.agent.is_some() {
        return Err("this host has no custom agents to select".to_owned());
    }
    if session.customizations.is_some() {
        return Err("this host does not keep customizations for automations".to_owned());
    }
    if definition.triggers.len() > MAX_TRIGGERS {
        return Err(format!(
            "an automation can have at most {MAX_TRIGGERS} triggers"
        ));
    }
    let mut ids = HashSet::new();
    for trigger in &definition.triggers {
        let id = match trigger {
            AutomationTrigger::Schedule(trigger) => &trigger.id,
            AutomationTrigger::Event(trigger) => &trigger.id,
        };
        if id.is_empty() || !ids.insert(id) {
            return Err(format!("trigger id {id:?} is empty or used twice"));
        }
        let trigger = match trigger {
            AutomationTrigger::Schedule(trigger) => trigger,
            AutomationTrigger::Event(trigger) => {
                webhook::check(trigger).map_err(|why| format!("trigger {id:?}: {why}"))?;
                continue;
            }
        };
        if let Some(AutomationMisfirePolicy::Unknown(policy)) = &trigger.misfire_policy {
            return Err(format!("unknown misfire policy {policy:?}"));
        }
        schedule_of(&trigger.schedule).map_err(|why| format!("trigger {:?}: {why}", trigger.id))?;
    }
    let (mut runs, mut dates) = (0, 0);
    for condition in definition.disable_conditions.iter().flatten() {
        match condition {
            AutomationDisableCondition::AfterRuns(after) => {
                runs += 1;
                if after.max < 1 {
                    return Err("afterRuns.max must be a positive number".to_owned());
                }
            }
            AutomationDisableCondition::AfterDate(after) => {
                dates += 1;
                if after.date.parse::<Timestamp>().is_err() {
                    return Err(format!("afterDate {:?} is not a timestamp", after.date));
                }
            }
        }
    }
    if runs > 1 || dates > 1 {
        return Err("each kind of disable condition can appear once".to_owned());
    }
    Ok(())
}

impl AutomationRecord {
    pub(crate) fn create(
        owner: OwnerId,
        resource: String,
        definition: AutomationDefinition,
        now: Timestamp,
    ) -> Result<Self, String> {
        check(&definition)?;
        let mut record = Self {
            owner,
            resource,
            run_count: after_runs(&definition).map(|_| 0),
            considered: BTreeMap::new(),
            definition,
            created_at: now.to_string(),
            modified_at: now.to_string(),
        };
        record.watch_from(now, |_| None);
        record.disable_if_met(now);
        Ok(record)
    }

    /// This automation with a client's changes.
    pub(crate) fn update(
        &self,
        changes: AutomationDefinitionPatch,
        now: Timestamp,
    ) -> Result<Self, String> {
        let mut next = self.clone();
        let definition = &mut next.definition;
        if let Some(title) = changes.title {
            definition.title = title;
        }
        if let Some(message) = changes.message {
            definition.message = message;
        }
        if let Some(session) = changes.session {
            definition.session = session;
        }
        if let Some(enabled) = changes.enabled {
            definition.enabled = enabled;
        }
        if let Some(triggers) = changes.triggers {
            definition.triggers = triggers;
        }
        if let Some(conditions) = changes.disable_conditions {
            definition.disable_conditions = Some(conditions);
        }
        if let Some(meta) = changes.meta {
            definition.meta = Some(meta);
        }
        check(definition)?;
        let switched_on = definition.enabled && !self.definition.enabled;
        next.run_count = after_runs(definition).map(|_| match self.run_count {
            Some(count) if !switched_on => count,
            _ => 0,
        });
        // What a schedule missed while it was off, or was another, is not made
        // up for.
        let before = (!switched_on).then_some(self);
        next.watch_from(now, |trigger| {
            let before = before?;
            let same = before.definition.triggers.iter().any(|old| {
                matches!(old, AutomationTrigger::Schedule(old)
                    if old.id == trigger.0 && old.schedule == *trigger.1)
            });
            before.considered.get(trigger.0).copied().filter(|_| same)
        });
        next.modified_at = now.to_string();
        next.disable_if_met(now);
        Ok(next)
    }

    /// Consider each trigger's occurrences from `now` on, or from where `kept`
    /// says it had got to.
    fn watch_from(
        &mut self,
        now: Timestamp,
        kept: impl Fn((&str, &AutomationSchedule)) -> Option<Timestamp>,
    ) {
        self.considered = self
            .definition
            .triggers
            .iter()
            .filter_map(|trigger| match trigger {
                AutomationTrigger::Schedule(trigger) => {
                    let from = kept((&trigger.id, &trigger.schedule)).unwrap_or(now);
                    Some((trigger.id.clone(), from))
                }
                AutomationTrigger::Event(_) => None,
            })
            .collect();
    }

    fn disable_if_met(&mut self, now: Timestamp) {
        if self.is_used_up(now) {
            self.definition.enabled = false;
        }
    }

    fn is_used_up(&self, now: Timestamp) -> bool {
        let runs = after_runs(&self.definition).zip(self.run_count);
        runs.is_some_and(|(max, count)| count >= max)
            || after_date(&self.definition).is_some_and(|date| now > date)
    }

    /// The earliest occurrence that still waits, which can be in the past.
    pub(crate) fn next_run_at(&self) -> Option<Timestamp> {
        if !self.definition.enabled {
            return None;
        }
        let until = after_date(&self.definition).unwrap_or(Timestamp::MAX);
        self.definition
            .triggers
            .iter()
            .filter_map(|trigger| match trigger {
                AutomationTrigger::Schedule(trigger) => {
                    let from = *self.considered.get(&trigger.id)?;
                    schedule_of(&trigger.schedule).ok()?.next_after(from)
                }
                AutomationTrigger::Event(_) => None,
            })
            .min()
            .filter(|at| *at <= until)
    }

    /// Whether [`Self::take_due`] has something to do. `next` is
    /// [`Self::next_run_at`], which takes long to find.
    pub(crate) fn is_due(&self, next: Option<Timestamp>, now: Timestamp) -> bool {
        self.definition.enabled
            && (after_date(&self.definition).is_some_and(|date| now > date)
                || next.is_some_and(|at| at <= now))
    }

    /// Undo what a clock that was ahead for a while did.
    pub(crate) fn not_ahead_of(&mut self, now: Timestamp) {
        for considered in self.considered.values_mut() {
            *considered = now.min(*considered);
        }
    }

    /// The webhook triggers.
    pub(crate) fn webhooks(&self) -> impl Iterator<Item = &AutomationEventTrigger> {
        webhooks_of(&self.definition)
    }

    /// Whether the owner switched it off, rather than that it is used up.
    pub(crate) fn is_switched_off(&self, now: Timestamp) -> bool {
        !self.definition.enabled && !self.is_used_up(now)
    }

    /// Count a run made of an event, unless the automation takes none now.
    pub(crate) fn take_event(&mut self, now: Timestamp) -> bool {
        self.disable_if_met(now);
        if !self.definition.enabled {
            return false;
        }
        if let Some(count) = &mut self.run_count {
            *count += 1;
        }
        self.disable_if_met(now);
        true
    }

    /// Deal with what is due: mark it considered, count it, and return the run
    /// to make of it. One at a time: `busy` says that a run a trigger started
    /// is not over yet.
    pub(crate) fn take_due(
        &mut self,
        now: Timestamp,
        busy: bool,
    ) -> Option<AutomationTriggeredRunOrigin> {
        if !self.definition.enabled {
            return None;
        }
        let until = after_date(&self.definition).unwrap_or(Timestamp::MAX);
        let mut oldest: Option<(Timestamp, Timestamp, AutomationTriggeredRunOrigin)> = None;
        for trigger in &self.definition.triggers {
            let AutomationTrigger::Schedule(trigger) = trigger else {
                continue;
            };
            let (Some(from), Ok(cron)) = (
                self.considered.get_mut(&trigger.id),
                schedule_of(&trigger.schedule),
            ) else {
                continue;
            };
            // The ones before the last are missed, and made up for by it.
            let Some(at) = cron.last_between(*from, now.min(until)) else {
                continue;
            };
            let late = now.duration_since(at) >= LATE;
            let skip = trigger.misfire_policy == Some(AutomationMisfirePolicy::Skip);
            if busy || (late && (skip || now > until)) {
                if skip || now > until {
                    *from = at;
                    let why = if now > until {
                        "it was missed, and the automation's end date has passed; run the automation by hand if needed"
                    } else if busy {
                        "the scheduled run before it is not over; end that run if it is stuck, or use the misfire policy runOnce to have this one wait"
                    } else {
                        "it was missed; run the automation by hand, or use the misfire policy runOnce to have missed ones made up for"
                    };
                    tracing::warn!(
                        surface = "agent_host",
                        action = "automation.skip",
                        automation = self.resource.rsplit('/').next(),
                        trigger = trigger.id,
                        scheduled_for = %at,
                        why,
                        "a scheduled run is skipped"
                    );
                }
                continue;
            }
            // Pick the longest wait, even when schedules coincide. The run
            // still represents the latest occurrence of that trigger.
            if let Some(due) = cron.next_after(*from)
                && oldest.as_ref().is_none_or(|(first, _, _)| due < *first)
            {
                let origin = AutomationTriggeredRunOrigin {
                    trigger_id: trigger.id.clone(),
                    scheduled_for: Some(at.to_string()),
                    catch_up: late.then_some(true),
                    event: None,
                };
                oldest = Some((due, at, origin));
            }
        }
        let run = oldest.map(|(_, at, origin)| {
            self.considered.insert(origin.trigger_id.clone(), at);
            if let Some(count) = &mut self.run_count {
                *count += 1;
            }
            origin
        });
        self.disable_if_met(now);
        run
    }
}
