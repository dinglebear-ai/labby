//! `agent_host.usage.report`: who used how many tokens in agent chats.
//!
//! A person sees their own use. `everyone` adds the others' and needs an
//! administrator, who then learns who used what, but not how another person
//! named an account, a pool or a chat.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan as _};
use labby_agent_host::usage::{Dimension, MAX_GROUPS, Query, Usage};
use labby_agent_host::{OwnerId, ProviderKind, SessionStore as _};
use serde_json::{Map, Value, json};

use super::{AgentHostDispatchContext, tool_error};
use crate::config::AgentHostPreferences;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{optional_bool, optional_str, to_json};

/// The action's name.
pub const REPORT: &str = "agent_host.usage.report";

const DEFAULT_DAYS: i64 = 7;
const DEFAULT_GROUPS: u64 = 50;
/// Longest value a report can be narrowed to.
pub(super) const MAX_VALUE: usize = 512;

/// Who asks, beyond the owner their own chats are filed under.
#[derive(Clone, Debug, Default)]
pub struct UsageCaller {
    /// Whether they may see everyone's use.
    pub is_admin: bool,
    /// The email of each person who has signed in, by the owner their chats
    /// are filed under. Only filled for an administrator who asks for
    /// everyone.
    pub people: BTreeMap<String, String>,
    /// What custom agents are called.
    pub agents: Arc<AgentHostPreferences>,
}

pub(super) async fn report(
    context: &AgentHostDispatchContext,
    params: &Value,
) -> Result<Value, ToolError> {
    let usage = super::installation_usage(&context.caller.agents).await?;
    report_from(context, &usage, params).await
}

async fn report_from(
    context: &AgentHostDispatchContext,
    usage: &Usage,
    params: &Value,
) -> Result<Value, ToolError> {
    let everyone = optional_bool(params, "everyone")?.unwrap_or(false);
    if everyone && !context.caller.is_admin {
        return Err(ToolError::Forbidden {
            message: "only an administrator can see everyone's token use; leave `everyone` out to see your own".into(),
            required_scopes: vec!["lab:admin".into()],
        });
    }
    let query = query(context, params, everyone)?;
    let by = query.by;
    let mut report = to_json(usage.report(query).await.map_err(tool_error)?)?;
    let names = Names::load(context, by, usage.machine()).await;
    for group in report["groups"].as_array_mut().into_iter().flatten() {
        let (name, yours) = names.of(by, group);
        group["name"] = Value::String(name);
        group["yours"] = Value::Bool(yours);
    }
    report["everyone"] = Value::Bool(everyone);
    Ok(report)
}

/// Whether `params` ask for more than the caller's own use.
pub fn is_for_everyone(params: &Value) -> bool {
    params["everyone"].as_bool() == Some(true)
}

pub(super) fn invalid(param: &str, message: impl Into<String>) -> ToolError {
    ToolError::InvalidParam {
        message: message.into(),
        param: param.into(),
    }
}

fn query(
    context: &AgentHostDispatchContext,
    params: &Value,
    everyone: bool,
) -> Result<Query, ToolError> {
    let (since, until, time_zone) = span(params)?;
    let by = match optional_str(params, "by")? {
        None => Dimension::Model,
        Some(name) => dimension("by", name)?,
    };
    let limit = match params.get("limit").filter(|limit| !limit.is_null()) {
        None => DEFAULT_GROUPS,
        Some(limit) => limit
            .as_u64()
            .filter(|limit| (1..=MAX_GROUPS as u64).contains(limit))
            .ok_or_else(|| invalid("limit", format!("`limit` must be from 1 to {MAX_GROUPS}")))?,
    };
    Ok(Query {
        owner: (!everyone).then(|| context.owner.clone()),
        since,
        until,
        by,
        only: only(params)?,
        time_zone,
        limit: usize::try_from(limit).unwrap_or(MAX_GROUPS),
    })
}

/// The time a report covers, and where its days begin.
pub(super) fn span(params: &Value) -> Result<(Timestamp, Timestamp, TimeZone), ToolError> {
    let time_zone = match optional_str(params, "time_zone")? {
        None => TimeZone::UTC,
        Some(name) => TimeZone::get(name).map_err(|_| {
            invalid(
                "time_zone",
                format!("`{name}` is no time zone; give one such as `America/New_York`"),
            )
        })?,
    };
    let until = time(params, "until", &time_zone)?.unwrap_or_else(Timestamp::now);
    let since = match time(params, "since", &time_zone)? {
        Some(since) => since,
        None => until
            .to_zoned(time_zone.clone())
            .checked_sub(DEFAULT_DAYS.days())
            .map_err(|_| invalid("until", "`until` is too early"))?
            .timestamp(),
    };
    Ok((since, until, time_zone))
}

/// A time in full, or a day, which begins at midnight in `time_zone`.
fn time(params: &Value, param: &str, time_zone: &TimeZone) -> Result<Option<Timestamp>, ToolError> {
    let Some(text) = optional_str(params, param)? else {
        return Ok(None);
    };
    let day = || {
        let date: jiff::civil::Date = text.parse().ok()?;
        Some(date.to_zoned(time_zone.clone()).ok()?.timestamp())
    };
    text.parse()
        .ok()
        .or_else(day)
        .map(Some)
        .ok_or_else(|| {
            invalid(
                param,
                format!("`{param}` must be a time such as `2026-12-25T09:00:00Z`, or a day such as `2026-12-25`"),
            )
        })
}

fn dimension(param: &str, name: &str) -> Result<Dimension, ToolError> {
    Dimension::parse(name).ok_or_else(|| {
        let known = Dimension::ALL.map(Dimension::as_str).join(", ");
        invalid(param, format!("`{name}` is not one of {known}"))
    })
}

fn only(params: &Value) -> Result<Vec<(Dimension, Option<String>)>, ToolError> {
    let wanted = match params.get("only") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(wanted)) => wanted,
        Some(_) => {
            return Err(invalid(
                "only",
                "`only` must be an object such as {\"account\": \"<id>\"}",
            ));
        }
    };
    wanted
        .iter()
        .map(|(name, value)| {
            let dimension = dimension("only", name)?;
            match value {
                Value::Null => Ok((dimension, None)),
                Value::String(value) if value.len() <= MAX_VALUE => {
                    Ok((dimension, Some(value.clone())))
                }
                _ => Err(invalid(
                    "only",
                    format!("`only.{name}` must be an id, or null for turns without one"),
                )),
            }
        })
        .collect()
}

/// What to call each group.
pub(super) struct Names<'a> {
    context: &'a AgentHostDispatchContext,
    machine: &'a str,
    /// The caller's own accounts, pools, chats or joined machines.
    own: HashMap<String, String>,
}

impl<'a> Names<'a> {
    pub(super) async fn load(
        context: &'a AgentHostDispatchContext,
        by: Dimension,
        machine: &'a str,
    ) -> Self {
        let owner = &context.owner;
        let own = match by {
            Dimension::Account => context.accounts.list(owner, None).await.map(|accounts| {
                let named = |account: labby_agent_host::accounts::Account| {
                    (account.id.as_str().to_owned(), account.label)
                };
                accounts.into_iter().map(named).collect()
            }),
            Dimension::Pool => context.accounts.pools(owner).await.map(|pools| {
                let named = |pool: labby_agent_host::accounts::Pool| {
                    (pool.id.as_str().to_owned(), pool.label)
                };
                pools.into_iter().map(named).collect()
            }),
            Dimension::Chat => titles(owner).await,
            Dimension::Machine => context.accounts.machines(owner).await.map(|machines| {
                let named = |machine: labby_agent_host::accounts::Machine| {
                    (machine.installation, machine.name)
                };
                machines.into_iter().map(named).collect()
            }),
            _ => Ok(HashMap::new()),
        };
        let own = own.unwrap_or_else(|error| {
            tracing::warn!(
                service = super::SERVICE,
                kind = error.kind(),
                %error,
                by = by.as_str(),
                "names for the usage report could not be read, so it shows ids"
            );
            HashMap::new()
        });
        Self {
            context,
            machine,
            own,
        }
    }

    /// A group's name, and whether it is the caller's own.
    pub(super) fn of(&self, by: Dimension, group: &Value) -> (String, bool) {
        let owner = group["owner"].as_str();
        let yours = owner == Some(self.context.owner.as_str());
        let Some(key) = group["key"].as_str() else {
            let none = match by {
                Dimension::Account => "No account",
                Dimension::Pool => "No pool",
                Dimension::Model => "Model not given",
                _ => "Unknown",
            };
            return (none.into(), yours);
        };
        let agent = || self.agent(group["provider"].as_str().unwrap_or_default());
        let whose = || match owner {
            Some(owner) if !yours => format!("{} of {}", short(key), self.person(owner)),
            _ => short(key),
        };
        let name = match by {
            Dimension::Person => self.person(key),
            Dimension::Machine if key == self.machine => "This Labby".into(),
            Dimension::Machine => match self.own.get(key) {
                Some(name) => name.clone(),
                None => format!("Linked Labby {}", short(key)),
            },
            Dimension::Agent => self.agent(key),
            Dimension::Model => key.into(),
            Dimension::Account => match self.own.get(key) {
                Some(label) => format!("{label} ({})", agent()),
                None if yours => format!("{} account you removed ({})", agent(), short(key)),
                None => format!("{} account {}", agent(), whose()),
            },
            Dimension::Pool => match self.own.get(key) {
                Some(label) => label.clone(),
                None if yours => format!("Pool you removed ({})", short(key)),
                None => format!("Pool {}", whose()),
            },
            Dimension::Chat => match self.own.get(key) {
                Some(title) if title.is_empty() => format!("Chat with no title ({})", short(key)),
                Some(title) => title.clone(),
                None if yours => format!("Chat not on this Labby ({})", short(key)),
                None => format!("Chat {}", whose()),
            },
        };
        (name, yours)
    }

    fn person(&self, owner: &str) -> String {
        if let Some(email) = self.context.caller.people.get(owner) {
            return email.clone();
        }
        if owner == labby_auth::static_session::STATIC_BEARER_SUBJECT {
            return "The server's shared token".into();
        }
        if owner == self.context.owner.as_str() {
            return "You".into();
        }
        format!("Person {}", short(owner))
    }

    fn agent(&self, provider: &str) -> String {
        match provider {
            "claude" => "Claude".into(),
            "codex" => "Codex".into(),
            other => (self.context.caller.agents.agents.iter())
                .find(|(kind, _)| ProviderKind::as_str(**kind) == other)
                .and_then(|(_, agent)| agent.label.clone())
                .unwrap_or_else(|| other.into()),
        }
    }
}

/// The start of an id, enough to tell two apart.
fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

async fn titles(owner: &OwnerId) -> labby_agent_host::Result<HashMap<String, String>> {
    let sessions = super::installation_sessions()
        .await
        .map_err(|error| labby_agent_host::AgentHostError::Unavailable(error.to_string()))?;
    let listed = sessions.list_sessions(owner).await?;
    let named = |session: labby_agent_host::SessionRecord| {
        (
            session.id.as_str().to_owned(),
            session.title.unwrap_or_default(),
        )
    };
    Ok(listed.into_iter().map(named).collect())
}

/// The report as a few short tables, for a terminal.
pub fn for_people(report: &Value) -> Value {
    let count = |value: &Value| match value.as_u64() {
        Some(count) => Value::String(grouped(count)),
        None => Value::String("unknown".into()),
    };
    let cost = |used: &Value| match used["cost_usd"].as_f64() {
        Some(cost) => format!("${cost:.2}"),
        None => "unknown".into(),
    };
    let line = |name: Value, used: &Value| {
        json!({
            "name": name,
            "input": count(&used["input_tokens"]),
            "cache read": count(&used["cache_read_tokens"]),
            "cache write": count(&used["cache_write_tokens"]),
            "output": count(&used["output_tokens"]),
            "total": count(&used["total_tokens"]),
            "turns": count(&used["turns"]),
            "cost": cost(used),
        })
    };
    let mut lines: Vec<Value> = (report["groups"].as_array().into_iter().flatten())
        .map(|group| line(group["name"].clone(), group))
        .collect();
    let totals = &report["totals"];
    lines.push(line("All".into(), totals));
    let mut shown = Map::new();
    for key in ["since", "until", "recorded_from"] {
        let to_the_second = |time: &str| {
            let time: Timestamp = time.parse().ok()?;
            time.round(jiff::Unit::Second).ok()
        };
        let time = report[key].as_str().and_then(to_the_second);
        shown.insert(
            key.replace('_', " "),
            time.map_or_else(|| report[key].clone(), |time| time.to_string().into()),
        );
    }
    let by = report["by"].as_str().unwrap_or_default();
    shown.insert(format!("by {by}"), Value::Array(lines));
    let notes = notes(report);
    if !notes.is_empty() {
        shown.insert("notes".into(), json!(notes));
    }
    Value::Object(shown)
}

/// What the numbers leave out, in words.
fn notes(report: &Value) -> Vec<String> {
    let totals = &report["totals"];
    let turns = |count: &Value, one: &str, more: &str| {
        let count = count.as_u64().filter(|count| *count > 0)?;
        Some(if count == 1 {
            format!("1 turn {one}")
        } else {
            format!("{} turns {more}", grouped(count))
        })
    };
    let mut notes = Vec::new();
    notes.extend(turns(
        &totals["turns_unknown"],
        "is not in the token counts, because its agent did not say what it used.",
        "are not in the token counts, because their agent did not say what they used.",
    ));
    notes.extend(turns(
        &totals["turns_partial"],
        "is counted only in part, because Labby stopped while it ran or one of its reports could not be read.",
        "are counted only in part, because Labby stopped while they ran or one of their reports could not be read.",
    ));
    notes.extend(turns(
        &report["turns_lost"],
        "is missing, because its use could not be saved for too long.",
        "are missing, because their use could not be saved for too long.",
    ));
    notes.extend(turns(
        &totals["turns_without_cost"],
        "has no known cost.",
        "have no known cost.",
    ));
    if totals["cost_usd"].is_number() {
        notes.push(
            "Costs are the agents' own estimates at API prices. A plan does not bill them.".into(),
        );
    }
    if let Some(more) = report["more_groups"].as_u64().filter(|more| *more > 0) {
        notes.push(format!(
            "{more} smaller lines are not listed. Raise --limit to see them."
        ));
    }
    if let Some(message) = report["recording"]["message"].as_str() {
        notes.push(message.to_owned());
    }
    notes
}

pub(super) fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests;
