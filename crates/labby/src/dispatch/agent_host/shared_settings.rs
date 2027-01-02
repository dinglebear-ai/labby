//! Settings that a person's other Labbys take from their main one, over the
//! [relay](super::relay).
//!
//! The main Labby sends what its `config.toml` says of the settings in
//! [`SETTINGS`], with each `sync`. A machine whose owner chose to follow it
//! writes them to its own `config.toml`, so they hold while the main Labby is
//! away and apply the way any change to that file does. A setting that is left
//! out there is left out here too.
//!
//! The list is closed, on both sides: nothing that says where a machine keeps
//! its files, how it is reached, what runs on it, who may use it, or that is
//! secret, crosses the relay. Neither does a switch that Labby's own settings
//! page asks to confirm.
//!
//! The owner's approval rules go the same way, with the same choice: they are
//! used beside the ones made on the machine, and are gone once it stops
//! following. Trusted folders are a machine's own and never cross.
//! `SharedSettings::rules` and `SharedSettings::take_rules` are all there is
//! to it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use labby_agent_host::OwnerId;
use labby_agent_host::accounts::Accounts;
use labby_agent_host::approvals::{Approvals, Rule};
use serde_json::Value;

use crate::config::followed::{ACP_V2, IDLE_STOP, SETTINGS};
use crate::config::{ConfigScalarPatch, ConfigScalarValue};

/// What the main Labby has of each setting; `null` for one it leaves out.
pub type Given = BTreeMap<String, Value>;

/// What taking the main Labby's settings did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Taken {
    /// The settings that are others now.
    pub changed: Vec<&'static str>,
    /// Those of them that count from this Labby's next start.
    pub at_restart: Vec<&'static str>,
    /// Those that this Labby cannot use, each with the reason.
    pub refused: Vec<String>,
}

/// One Labby's `config.toml`, as far as it is shared.
#[derive(Clone)]
pub struct SharedSettings {
    file: PathBuf,
    /// Offers agents ACP v2, or stops that, without a restart.
    offer_acp_v2: Arc<dyn Fn(bool) + Send + Sync>,
    /// Hears whose settings are taken here now, by that Labby's name.
    followed: Arc<dyn Fn(Option<String>) + Send + Sync>,
    /// What people allowed agents for good.
    approvals: Option<Approvals>,
    /// See [`Self::hold`].
    choice: Arc<tokio::sync::Mutex<()>>,
}

/// While this is held, whose settings are taken here does not change.
pub(super) type Held = Arc<tokio::sync::OwnedMutexGuard<()>>;

impl SharedSettings {
    pub fn new(file: PathBuf, offer_acp_v2: Arc<dyn Fn(bool) + Send + Sync>) -> Self {
        Self {
            file,
            offer_acp_v2,
            followed: Arc::new(|_| {}),
            approvals: None,
            choice: Arc::default(),
        }
    }

    #[must_use]
    pub fn with_followed(mut self, followed: Arc<dyn Fn(Option<String>) + Send + Sync>) -> Self {
        self.followed = followed;
        self
    }

    #[must_use]
    pub fn with_approvals(mut self, approvals: Approvals) -> Self {
        self.approvals = Some(approvals);
        self
    }

    /// The approval rules of `owner` for a machine that follows this Labby.
    /// `None` when they can't be read: it then keeps those it has.
    pub(super) async fn rules(&self, owner: &OwnerId) -> Option<Vec<Rule>> {
        let rules = self.approvals.as_ref()?.to_followers(owner).await;
        rules.inspect_err(rules_failed).ok()
    }

    /// Use the approval rules `given` by the Labby that `owner` follows, and no
    /// others of it. `None` when it follows none any more. `held` is let go when
    /// that is done, also when nobody waits for it: so nothing that was under
    /// way still writes once the owner stopped it.
    pub(super) async fn take_rules(
        &self,
        owner: &OwnerId,
        given: Option<Vec<Rule>>,
        held: &Held,
    ) -> Result<(), crate::dispatch::error::ToolError> {
        let Some(approvals) = &self.approvals else {
            return Ok(());
        };
        let taken = approvals
            .follow(owner, given.unwrap_or_default(), Arc::clone(held))
            .await;
        taken.inspect_err(rules_failed).map_err(super::tool_error)
    }

    /// Say whose settings are taken here, after that can have changed.
    pub(super) async fn say_followed(&self, accounts: &Accounts) {
        match accounts.settings_from().await {
            Ok(from) => (self.followed)(from.map(|(_, labby)| labby)),
            Err(error) => tracing::warn!(
                service = super::SERVICE,
                event = "relay.settings",
                outcome = "failed",
                reason = %error,
                "whose settings this Labby takes could not be read"
            ),
        }
    }

    /// To be held from reading whose settings are taken until they are, and by
    /// whoever changes that. So once a person has stopped it, nothing that was
    /// under way still writes.
    pub(super) async fn hold(&self) -> Held {
        Arc::new(Arc::clone(&self.choice).lock_owned().await)
    }

    /// What this Labby's file says now.
    pub async fn given(&self) -> Result<Given, String> {
        let file = self.file.clone();
        let read = tokio::task::spawn_blocking(move || match std::fs::read_to_string(&file) {
            Ok(text) => given(&text),
            // Labby runs without one, on its built-in settings.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => given(""),
            Err(error) => Err(format!("config.toml cannot be read: {error}")),
        });
        read.await.unwrap_or_else(|_| Err("it panicked".into()))
    }

    /// Make this Labby's settings those of the main one. What the main Labby
    /// does not say, or this one does not know, stays.
    pub(super) async fn take(&self, given: Given, held: Held) -> Result<Taken, String> {
        let here = self.given().await?;
        let mut taken = Taken::default();
        let mut patches = Vec::new();
        for &name in SETTINGS {
            let Some(value) = given.get(name) else {
                continue;
            };
            if here.get(name) == Some(value) {
                continue;
            }
            match patch(name, value) {
                Ok(patch) => patches.push((name, patch)),
                Err(why) => taken.refused.push(format!("{name}: {why}")),
            }
        }
        if patches.is_empty() {
            return Ok(taken);
        }
        let (file, offer_acp_v2) = (self.file.clone(), Arc::clone(&self.offer_acp_v2));
        let written = tokio::task::spawn_blocking(move || {
            // Also when nobody waits for this any more.
            let _held = held;
            let write = |patches: &[ConfigScalarPatch]| {
                crate::config::patch_config_scalars(&file, patches)
                    .map(|outcome| outcome.config.agent_host.acp_v2)
                    .map_err(|error| format!("{error:#}"))
            };
            let all: Vec<_> = patches.iter().map(|(_, patch)| patch.clone()).collect();
            let (mut changed, mut refused) = (Vec::new(), Vec::new());
            let mut acp_v2 = write(&all).ok();
            if acp_v2.is_some() {
                changed.extend(patches.into_iter().map(|(name, _)| name));
            } else {
                // One that this version refuses does not hold up the others.
                for (name, patch) in patches {
                    match write(std::slice::from_ref(&patch)) {
                        Ok(offer) => {
                            changed.push(name);
                            acp_v2 = Some(offer);
                        }
                        Err(why) => refused.push(format!("{name}: {why}")),
                    }
                }
            }
            if let Some(offer) = acp_v2.filter(|_| changed.contains(&ACP_V2)) {
                offer_acp_v2(offer);
            }
            (changed, refused)
        });
        let (changed, refused): (Vec<&'static str>, Vec<String>) =
            written.await.map_err(|_| "it panicked".to_owned())?;
        taken.at_restart = (changed.iter().copied())
            .filter(|name| *name == IDLE_STOP)
            .collect();
        taken.changed = changed;
        taken.refused.extend(refused);
        Ok(taken)
    }
}

/// The rules the main Labby sent. One that a newer Labby says in another way is
/// left out: to keep the old list for it would also keep what was removed there.
pub(super) fn readable(rules: Vec<Value>) -> Vec<Rule> {
    let read = |rule| serde_json::from_value(rule).ok();
    rules.into_iter().filter_map(read).collect()
}

fn rules_failed(error: &labby_agent_host::AgentHostError) {
    tracing::warn!(
        service = super::SERVICE,
        event = "relay.approvals",
        outcome = "failed",
        kind = error.kind(),
        %error,
        "approval rules could not be shared"
    );
}

fn given(text: &str) -> Result<Given, String> {
    // The parser's own message can quote a line, which can hold a secret.
    let table: toml::Table = text.parse().map_err(|_| "config.toml is not valid TOML")?;
    let look = |name: &str| {
        let mut parts = name.split('.');
        let first = table.get(parts.next()?)?;
        let found = parts.try_fold(first, |value, part| value.get(part))?;
        serde_json::to_value(found).ok()
    };
    let settings = SETTINGS.iter();
    Ok(settings
        .map(|name| ((*name).to_owned(), look(name).unwrap_or_default()))
        .collect())
}

/// `value` for the setting `name`. Whether it can be that is checked as the
/// file is written, by reading it the way Labby does when it starts.
fn patch(name: &'static str, value: &Value) -> Result<ConfigScalarPatch, String> {
    let value = match value {
        Value::Null => ConfigScalarValue::UnsetOptional,
        Value::Bool(on) => ConfigScalarValue::Bool(*on),
        Value::Number(number) if number.is_i64() => {
            ConfigScalarValue::I64(number.as_i64().unwrap_or_default())
        }
        _ => return Err("the value is of another kind".into()),
    };
    Ok(ConfigScalarPatch::new(name, value))
}

#[cfg(test)]
#[path = "shared_settings/tests.rs"]
mod tests;
