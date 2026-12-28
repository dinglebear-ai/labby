//! Webhook triggers: gives them an address and a key, and makes runs of the
//! requests that come there.
//!
//! Anyone can send to an address, so nothing is stored, and no lock that
//! others need is taken, before the signature is checked.

use std::pin::Pin;

use tracing::Instrument as _;

use super::*;
use crate::SecretValue;
use crate::host::automations::webhook::{Call, Signed, judge, new_key};
use crate::store::Webhook;

/// Most runs of one automation that are not over. More would only wait.
const MOST_ACTIVE: usize = 100;
/// How long a tool that a webhook has Labby call may take.
const CALL_TIME: std::time::Duration = std::time::Duration::from_secs(30);
/// Longest address looked up.
const MAX_ADDRESS: usize = 64;

/// What became of a request to a webhook's address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receipt {
    /// It has a run, now or since it was first sent.
    Accepted,
    /// Genuine, and not what the trigger asks for, or the automation is off.
    Ignored,
    /// No webhook has this address.
    Unknown,
    /// Not signed with the webhook's key, or not lately.
    Forged,
    /// Signed, but not an event the trigger can read: why.
    Unreadable(&'static str),
    /// There were too many runs lately. The sender should try again later.
    Busy,
    /// It could not be stored. The sender should try again soon.
    Unavailable,
}

/// A webhook trigger's address, and the key to give its sender. The key is not
/// shown again.
#[derive(Debug)]
pub struct OpenedWebhook {
    /// The last part of its URL.
    pub address: String,
    /// `whsec_` and the key in base64.
    pub key: SecretValue,
}

type Answer<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A host's webhooks, for surfaces that should not name its type parameters.
pub trait Webhooks: Send + Sync {
    /// Whether there is a webhook at `address`, to ask before a body is read.
    /// `Err` is the answer to give at once.
    fn knows<'a>(&'a self, address: &'a str) -> Answer<'a, Result<(), Receipt>>;

    /// Take a request to `address`.
    fn receive<'a>(
        &'a self,
        address: &'a str,
        signed: Signed<'a>,
        body: &'a [u8],
    ) -> Answer<'a, Receipt>;

    /// Give a trigger of the owner's automation a new key. The one before stops
    /// working; the address stays.
    fn open<'a>(
        &'a self,
        owner: &'a OwnerId,
        automation: &'a str,
        trigger: &'a str,
    ) -> Answer<'a, crate::Result<OpenedWebhook>>;
}

impl<S, P, A, M> Webhooks for Host<S, P, A, M>
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    fn knows<'a>(&'a self, address: &'a str) -> Answer<'a, Result<(), Receipt>> {
        Box::pin(async {
            let automations = self.inner.automations.get().ok_or(Receipt::Unavailable)?;
            find(automations, address).await.map(drop)
        })
    }

    fn receive<'a>(
        &'a self,
        address: &'a str,
        signed: Signed<'a>,
        body: &'a [u8],
    ) -> Answer<'a, Receipt> {
        let inner = Arc::clone(&self.inner);
        let (address, body) = (address.to_owned(), body.to_vec());
        let [id, timestamp, signature] =
            [signed.id, signed.timestamp, signed.signature].map(|part| part.map(str::to_owned));
        // On its own: a sender that hangs up while its event is being stored
        // would leave one that no run is made of.
        let taking = tokio::spawn(
            async move {
                let signed = Signed {
                    id: id.as_deref(),
                    timestamp: timestamp.as_deref(),
                    signature: signature.as_deref(),
                };
                receive(&inner, &address, signed, &body).await
            }
            .in_current_span(),
        );
        Box::pin(async { taking.await.unwrap_or(Receipt::Unavailable) })
    }

    fn open<'a>(
        &'a self,
        owner: &'a OwnerId,
        automation: &'a str,
        trigger: &'a str,
    ) -> Answer<'a, crate::Result<OpenedWebhook>> {
        Box::pin(open(&self.inner, owner, automation, trigger))
    }
}

async fn find(automations: &Automations, address: &str) -> Result<Webhook, Receipt> {
    if address.len() > MAX_ADDRESS {
        return Err(Receipt::Unknown);
    }
    let found = automations.store.webhook(address).await;
    let found = found.map_err(|error| {
        tracing::error!(
            surface = "agent_host",
            action = "webhook.find",
            kind = error.kind(),
            "a webhook's key could not be read, so its events are refused; if this goes on, open the webhook again and give its sender the new key"
        );
        Receipt::Unavailable
    })?;
    found.ok_or(Receipt::Unknown)
}

async fn open<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    owner: &OwnerId,
    automation: &str,
    trigger: &str,
) -> crate::Result<OpenedWebhook> {
    let automations = inner.automations.get().ok_or_else(|| {
        crate::AgentHostError::Conflict("this host runs no automations now".to_owned())
    })?;
    // Neither is removed meanwhile.
    let _changing = automations.changes.lock().await;
    let record = inner.dispatcher.lock().automation(owner, automation);
    let record = record
        .ok_or_else(|| crate::AgentHostError::NotFound(format!("automation {automation}")))?;
    if !record.webhooks().any(|webhook| webhook.id == trigger) {
        return Err(crate::AgentHostError::NotFound(format!(
            "webhook trigger {trigger:?} in {automation}"
        )));
    }
    if let Admission::No(why) | Admission::Unknown(why) = automations.gate.admits(owner).await {
        return Err(crate::AgentHostError::Conflict(why));
    }
    let key = new_key();
    let webhook = Webhook {
        owner: owner.clone(),
        automation: automation.to_owned(),
        trigger_id: trigger.to_owned(),
        key: key.clone(),
    };
    let address = automations.store.put_webhook(webhook).await?;
    tracing::info!(
        surface = "agent_host",
        action = "webhook.open",
        automation = last_part(automation),
        trigger,
        "a webhook has a new key"
    );
    Ok(OpenedWebhook { address, key })
}

async fn receive<S, P, A, M>(
    inner: &Arc<Inner<S, P, A, M>>,
    address: &str,
    signed: Signed<'_>,
    body: &[u8],
) -> Receipt {
    let Some(automations) = inner.automations.get() else {
        return Receipt::Unavailable;
    };
    let webhook = match find(automations, address).await {
        Ok(webhook) => webhook,
        Err(receipt) => return receipt,
    };
    let (owner, automation) = (&webhook.owner, &webhook.automation);
    let trigger = &webhook.trigger_id;
    let asked_by = || {
        let record = inner.dispatcher.lock().automation(owner, automation)?;
        let trigger = record.webhooks().find(|asks| asks.id == *trigger).cloned();
        trigger.map(|trigger| (record, trigger))
    };
    let Some((_, asks)) = asked_by() else {
        return Receipt::Unknown;
    };
    let refused = |outcome: &str, why: &str| {
        tracing::info!(
            surface = "agent_host",
            action = "webhook.receive",
            automation = last_part(automation),
            trigger,
            outcome,
            why,
            "a webhook's request starts no run"
        );
    };
    let now = Timestamp::now();
    let mut event = match judge(&asks, &webhook.key, &signed, body, now) {
        Verdict::Run(event) => event,
        Verdict::Skip(why) => {
            refused("ignored", why);
            return Receipt::Ignored;
        }
        Verdict::Forged => {
            refused(
                "forged",
                "its signature or time is wrong; check that the sender has the newest key and the trigger the right signature",
            );
            return Receipt::Forged;
        }
        Verdict::Unreadable(why) => {
            refused("unreadable", why);
            return Receipt::Unreadable(why);
        }
    };
    let request_id = event.request_id(trigger);
    let _changing = automations.changes.lock().await;
    // The owner may have changed the trigger, the key or both since. The sender
    // tries again, and is judged by what holds then.
    let still = find(automations, address).await;
    let Some((mut record, _)) =
        asked_by().filter(|(_, now)| *now == asks && still.is_ok_and(|now| now.key == webhook.key))
    else {
        refused(
            "changed",
            "its webhook was changed at that moment; it is asked for again",
        );
        return Receipt::Unavailable;
    };
    let known = automations
        .store
        .requested_run(owner, automation, &request_id);
    match known.await {
        Ok(None) => {}
        Ok(Some(run)) => {
            tracing::info!(
                surface = "agent_host",
                action = "webhook.receive",
                automation = last_part(automation),
                run = last_part(&run),
                trigger,
                outcome = "repeated",
                "a webhook's request came again, and has its run"
            );
            return Receipt::Accepted;
        }
        Err(error) => return unavailable(automation, &error),
    }
    let Some(lease) = inner.dispatcher.enter_automation_work() else {
        return Receipt::Busy;
    };
    if let Admission::No(why) = automations.gate.admits(owner).await {
        refused("ownerNotAllowed", &why);
        return Receipt::Unavailable;
    }
    let (lately, active) = {
        let core = inner.dispatcher.lock();
        core.event_runs(owner, automation, trigger, now)
    };
    if lately >= event.most_per_hour || active >= MOST_ACTIVE {
        tracing::warn!(
            surface = "agent_host",
            action = "webhook.receive",
            automation = last_part(automation),
            trigger,
            outcome = "busy",
            lately,
            active,
            "a webhook made too many runs lately, so its sender is told to try later; narrow the trigger's filters or raise its mostPerHour"
        );
        return Receipt::Busy;
    }
    if !record.take_event(now) {
        refused("ignored", "the automation is off; enable it to take events");
        return Receipt::Ignored;
    }
    let origin = AutomationTriggeredRunOrigin {
        trigger_id: trigger.clone(),
        scheduled_for: None,
        catch_up: None,
        event: json!({"type": WEBHOOK, "id": event.id})
            .as_object()
            .cloned(),
    };
    let mut run = new_run(
        owner.clone(),
        automation.clone(),
        AutomationRunOrigin::Trigger(origin),
        Some(request_id),
        now,
    );
    let received = event.received.take();
    run.event = Some(Arc::new(*event));
    // Answered only once it is stored: the sender does not send it again.
    let claim = automations.protect_update_claim(lease);
    if let Err(error) = automations.store.claim_run(&run, Some(&record)).await {
        return unavailable(automation, &error);
    }
    log_queued(&run);
    automations.retain_update_run(&run, claim.confirmed());
    if let Some(received) = received {
        call(automations, &run, "received", received);
    }
    let mut core = inner.dispatcher.lock();
    core.add_run(run, Some(record));
    core.signal(Signal::Wake);
    Receipt::Accepted
}

/// Make one of a webhook's calls beside everything else. It is made once: Labby
/// cannot tell whether a tool that failed did its work, and a second try could
/// send a message twice.
pub(super) fn call(automations: &Automations, run: &RunRecord, when: &'static str, call: Call) {
    let gate = Arc::clone(&automations.gate);
    let owner = run.owner.clone();
    let automation = last_part(&run.state.automation).to_owned();
    let id = last_part(&run.state.resource).to_owned();
    let session = run.state.primary_session.as_deref().map(last_part);
    let session = session.map(str::to_owned);
    let outcome = automations
        .update_run_lease(run)
        .map(|lease| automations.protect_update_claim(lease));
    tokio::spawn(async move {
        let calling = gate.call(&owner, &call.tool, call.arguments);
        let done = tokio::time::timeout(CALL_TIME, calling).await;
        let done = done.unwrap_or_else(|_| Err("it took more than 30 seconds".to_owned()));
        // A local timeout or tool error cannot establish the remote outcome.
        // Keep the same uncertainty blocker on cancellation/error; do not
        // replay callbacks or change their ordinary success/error reporting.
        if done.is_ok()
            && let Some(outcome) = outcome
        {
            drop(outcome.confirmed());
        }
        let (action, tool) = ("webhook.call", &call.tool);
        match done {
            Ok(()) => tracing::info!(
                surface = "agent_host",
                action,
                automation,
                run = id,
                session,
                when,
                tool,
                "a webhook's tool was called"
            ),
            Err(why) => tracing::warn!(
                surface = "agent_host",
                action,
                automation,
                run = id,
                session,
                when,
                tool,
                why,
                "a webhook's tool failed and is not called again; an answer it was to send is in the run's session"
            ),
        }
    });
}

/// Say why a run's answer is not sent.
pub(super) fn withheld(run: &RunRecord, why: &str) {
    tracing::warn!(
        surface = "agent_host",
        action = "webhook.call",
        automation = last_part(&run.state.automation),
        run = last_part(&run.state.resource),
        session = run.state.primary_session.as_deref().map(last_part),
        when = "answered",
        why,
        "a webhook's answer is not sent; it is in the run's session"
    );
}

fn unavailable(automation: &str, error: &crate::AgentHostError) -> Receipt {
    tracing::error!(
        surface = "agent_host",
        action = "webhook.receive",
        automation = last_part(automation),
        kind = error.kind(),
        "a webhook's event could not be stored, so its sender is asked to send it again; check that Labby can write its session index"
    );
    Receipt::Unavailable
}
