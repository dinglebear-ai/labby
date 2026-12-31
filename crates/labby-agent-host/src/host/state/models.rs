//! The models of the agents, as each owner's root state lists them.
//!
//! Plans offer different models, so a list is its owner's: every owner is sent
//! `root/agentsChanged` with the agents and their own models. The replay ring is
//! every owner's, so it holds none of these. A client that comes back gets the
//! last one instead.

use std::collections::HashSet;

use ahp_types::actions::StateAction;
use ahp_types::state::{AgentInfo, Message, SessionConfigPropertySchema, SessionModelInfo};
use serde_json::{Map, Value, json};

use super::{Core, Kind, kind_of, notification};
use crate::map::models;
use crate::{AccountId, OwnerId, ProviderKind};

/// The models of each agent, by its provider.
pub(super) type Models = Vec<(String, Vec<SessionModelInfo>)>;

/// The setting's choices as models of `provider`. Only what the agent says of
/// them: no limits, and no vendor.
fn listed(provider: &str, setting: SessionConfigPropertySchema) -> Vec<SessionModelInfo> {
    let names = setting.enum_labels.unwrap_or_default();
    let about = setting.enum_descriptions.unwrap_or_default();
    let ids = setting.r#enum.unwrap_or_default();
    ids.iter()
        .enumerate()
        .filter_map(|(at, id)| {
            let id = id.as_str()?;
            let description = about.get(at).filter(|about| !about.is_empty());
            Some(SessionModelInfo {
                id: id.to_owned(),
                provider: provider.to_owned(),
                name: names.get(at).map_or(id, String::as_str).to_owned(),
                max_context_window: None,
                max_output_tokens: None,
                max_prompt_tokens: None,
                supports_vision: None,
                policy_state: None,
                config_schema: None,
                meta: description
                    .map(|about| Map::from_iter([("description".to_owned(), json!(about))])),
                vendor: None,
            })
        })
        .collect()
}

impl Core {
    /// The agents with the models of `owner`'s own accounts.
    pub(super) fn agents_for(&self, owner: &OwnerId) -> Vec<AgentInfo> {
        let shown = self.models_shown.get(owner);
        let mut agents = self.root.agents.clone();
        for agent in &mut agents {
            let mut models = shown.into_iter().flatten();
            let models = models.find(|(provider, _)| *provider == agent.provider);
            agent.models = models.map_or_else(Vec::new, |(_, all)| all.clone());
        }
        agents
    }

    /// What `owner` can pick from for each agent: the models of all accounts of
    /// theirs, each once.
    fn models_of(&self, owner: &OwnerId) -> Models {
        let agents = self.root.agents.iter();
        let agents = agents.filter_map(|agent| {
            let provider = ProviderKind::from_name(&agent.provider).ok()?;
            let mut models: Vec<SessionModelInfo> = Vec::new();
            for setting in self.model_settings(owner, provider) {
                for model in listed(&agent.provider, setting) {
                    if !models.iter().any(|known| known.id == model.id) {
                        models.push(model);
                    }
                }
            }
            (!models.is_empty()).then(|| (agent.provider.clone(), models))
        });
        agents.collect()
    }

    /// The model setting of each of `owner`'s accounts with `provider`.
    fn model_settings(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
    ) -> Vec<SessionConfigPropertySchema> {
        let accounts = self.looks.accounts(owner, provider);
        if accounts.is_empty() {
            // Nobody has asked the agent yet, or it has no accounts.
            let setting = self.model_setting(owner, provider, None);
            return setting.into_iter().collect();
        }
        let setting = |account: &AccountId| self.model_setting(owner, provider, Some(account));
        accounts.iter().filter_map(setting).collect()
    }

    /// `owner`'s models may be others now: tell their clients if so.
    pub(super) fn refresh_models(&mut self, owner: &OwnerId) {
        let models = self.models_of(owner);
        let shown = self.models_shown.get(owner);
        if shown.map_or(models.is_empty(), |shown| *shown == models) {
            return;
        }
        self.models_shown.insert(owner.clone(), models);
        self.seq += 1;
        self.agents_changed.insert(owner.clone(), self.seq);
        self.send_agents(owner);
    }

    /// The agents themselves changed, for everybody.
    pub(super) fn set_agents(&mut self, agents: Vec<AgentInfo>) {
        self.root.agents = agents;
        self.seq += 1;
        self.agents_changed_for_all = self.seq;
        let owners: HashSet<OwnerId> = self.conns.values().map(|conn| conn.owner.clone()).collect();
        for owner in owners {
            self.send_agents(&owner);
        }
    }

    fn send_agents(&mut self, owner: &OwnerId) {
        let envelope = self.agents_envelope(owner, self.seq);
        self.send_root(owner, notification("action", envelope));
    }

    fn agents_envelope(&self, owner: &OwnerId, seq: u64) -> Value {
        json!({
            "channel": ahp_types::common::ROOT_RESOURCE_URI,
            "action": {"type": "root/agentsChanged", "agents": self.agents_for(owner)},
            "serverSeq": seq,
        })
    }

    /// What `owner`'s root state shows since `floor` that the replay ring does
    /// not hold, oldest first.
    pub(super) fn missed_of_root(&self, owner: &OwnerId, floor: u64) -> Vec<(u64, Value)> {
        let mut missed = Vec::new();
        let counted = self.sessions_changed.get(owner).copied().unwrap_or(0);
        if counted > floor {
            missed.push((counted, self.session_count_envelope(owner, counted)));
        }
        let agents = self.agents_changed.get(owner).copied().unwrap_or(0);
        let agents = agents.max(self.agents_changed_for_all);
        if agents > floor {
            missed.push((agents, self.agents_envelope(owner, agents)));
        }
        missed.sort_by_key(|(seq, _)| *seq);
        missed
    }

    /// Whether `uri` is the root and shows something else since `floor` that the
    /// replay ring does not hold.
    pub(super) fn missed_root(&self, owner: &OwnerId, uri: &str, floor: u64) -> bool {
        kind_of(uri) == Some(Kind::Root) && !self.missed_of_root(owner, floor).is_empty()
    }

    /// Have the message of a turn that starts say which model it goes to, if it
    /// names none and that is known.
    pub(super) fn record_model(&self, channel: &str, action: &mut StateAction) {
        let StateAction::ChatTurnStarted(start) = action else {
            return;
        };
        if start.message.model.is_some() || start.turn_id.starts_with(crate::map::NOTICE_TURN) {
            return;
        }
        if let Some(model) = self.model_now(channel) {
            models::record(&mut start.message, &model);
        }
    }

    /// The same for a turn that is resumed: a message that named no model goes to
    /// the one the chat has now.
    pub(super) fn record_resumed(&mut self, channel: &str, action: &StateAction) {
        if !matches!(action, StateAction::ChatTurnResume(_)) {
            return;
        }
        let model = self.model_now(channel);
        let turn = self.chats.get_mut(channel);
        let turn = turn.and_then(|chat| chat.state.active_turn.as_mut());
        let message = turn.map(|turn| &mut turn.message);
        let unnamed =
            |message: &&mut Message| message.model.is_none() || models::is_recorded(message);
        if let (Some(message), Some(model)) = (message.filter(unnamed), model) {
            models::record(message, &model);
        }
    }

    /// The model that the agent of a chat is set to, if that is known.
    fn model_now(&self, channel: &str) -> Option<String> {
        let entry = self.session_of(channel);
        let entry = entry.and_then(|uri| self.sessions.get(&uri));
        // A subagent has a model of its own, which nothing says here.
        let own = entry.filter(|entry| entry.state.default_chat.as_deref() == Some(channel));
        let state = &own?.state;
        let offered = state.meta.as_ref().and_then(|meta| meta.get("acpSession"));
        let key = match offered {
            Some(offered) => crate::map::config::model_option(offered),
            None => Some("model"),
        };
        let values = state.config.as_ref().map(|config| &config.values);
        let model = key.zip(values).and_then(|(key, values)| values.get(key));
        model.and_then(Value::as_str).map(str::to_owned)
    }
}
