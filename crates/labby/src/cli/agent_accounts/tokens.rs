//! `labby auth account tokens`: who used how many tokens in agent chats.

use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, ValueEnum};
use serde_json::{Map, Value, json};

use super::{SERVICE, ToolError, find, list_accounts};
use crate::cli::helpers::run_action_command;
use crate::dispatch::agent_host::usage::{REPORT, for_people};
use crate::live_gateway::LiveGateway;
use crate::output::OutputFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SplitBy {
    Person,
    Machine,
    Account,
    Pool,
    Agent,
    Model,
    Chat,
}

impl SplitBy {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Machine => "machine",
            Self::Account => "account",
            Self::Pool => "pool",
            Self::Agent => "agent",
            Self::Model => "model",
            Self::Chat => "chat",
        }
    }
}

#[derive(Debug, Args)]
pub struct TokensArgs {
    /// What to split the tokens by.
    #[arg(long, value_enum, default_value_t = SplitBy::Model)]
    pub by: SplitBy,
    /// Count turns that started since this time or day, such as 2026-12-25; the last 7 days when left out.
    #[arg(long, value_name = "TIME")]
    pub since: Option<String>,
    /// Count turns that started before this time or day; now when left out.
    #[arg(long, value_name = "TIME")]
    pub until: Option<String>,
    /// Show everyone's use, not only yours. Needs an administrator.
    #[arg(long)]
    pub everyone: bool,
    /// Count only turns with this value, such as agent=codex or account=work; "none" is a turn without one. Repeat for more.
    #[arg(long, value_name = "WHAT=VALUE")]
    pub only: Vec<String>,
    /// How many lines to list, the largest first.
    #[arg(long, default_value_t = 50)]
    pub limit: u32,
}

pub async fn run(args: TokensArgs, live: LiveGateway, format: OutputFormat) -> Result<ExitCode> {
    let only = wanted(&args.only)?;
    let accounts = if only.contains_key("account") {
        list_accounts(&live).await?
    } else {
        Value::Null
    };
    let pools = if only.contains_key("pool") {
        live.dispatch_agent_host_action("agent_host.pools.list", json!({}))
            .await?
    } else {
        Value::Null
    };
    let params = params(args, only, &accounts, &pools)?;
    let send = |action: String, params: Value| async move {
        let report = live
            .dispatch_agent_host_action(&action, params)
            .await
            .map_err(|error| match error.kind() {
                "unknown_action" => ToolError::Sdk {
                    sdk_kind: "not_found".into(),
                    message: format!(
                        "The Labby at {} is too old to record token use. Update it with `labby host update`.",
                        live.server_url()
                    ),
                },
                _ => error,
            })?;
        Ok(if format.is_json() {
            report
        } else {
            for_people(&report)
        })
    };
    run_action_command(SERVICE, REPORT.to_owned(), params, format, send).await
}

/// `--only` as an object, checked before the server is asked anything.
fn wanted(only: &[String]) -> Result<Map<String, Value>, ToolError> {
    let mut wanted = Map::new();
    for pair in only {
        let invalid = |message: String| ToolError::InvalidParam {
            message,
            param: "only".into(),
        };
        let (what, value) = pair.split_once('=').ok_or_else(|| {
            invalid(format!(
                "`--only {pair}` needs a value, such as `--only agent=codex`."
            ))
        })?;
        let what = SplitBy::from_str(what, true).map_err(|_| {
            invalid(format!(
                "`{what}` is not one of person, machine, account, pool, agent, model or chat."
            ))
        })?;
        let value = match value {
            "" => return Err(invalid(format!("`--only {pair}` names nothing."))),
            "none" => Value::Null,
            value => value.into(),
        };
        if wanted.insert(what.as_str().into(), value).is_some() {
            return Err(invalid(format!(
                "Give `--only {}=...` once. Two values can never both be true of a turn.",
                what.as_str()
            )));
        }
    }
    Ok(wanted)
}

fn params(
    args: TokensArgs,
    mut only: Map<String, Value>,
    accounts: &Value,
    pools: &Value,
) -> Result<Value, ToolError> {
    for (what, listed) in [("account", accounts), ("pool", pools)] {
        if let Some(value) = only.get_mut(what)
            && let Some(name) = value.as_str()
        {
            // Another person's has no name here, so its id is taken as given.
            *value = match find(listed, name, None, what) {
                Ok(found) => found["id"].clone(),
                Err(_) if args.everyone => name.into(),
                Err(error) => return Err(error),
            };
        }
    }
    let mut params = json!({
        "by": args.by.as_str(),
        "everyone": args.everyone,
        "limit": args.limit,
        "only": only,
    });
    for (key, value) in [("since", args.since), ("until", args.until)] {
        if let Some(value) = value {
            params[key] = value.into();
        }
    }
    // Days then begin where the caller is, and not where the server is.
    if let Some(name) = jiff::tz::TimeZone::system().iana_name() {
        params["time_zone"] = name.into();
    }
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(only: &[&str]) -> TokensArgs {
        TokensArgs {
            by: SplitBy::Chat,
            since: Some("2026-12-01".into()),
            until: None,
            everyone: false,
            only: only.iter().map(|&pair| pair.to_owned()).collect(),
            limit: 5,
        }
    }

    #[test]
    fn names_become_ids_and_none_becomes_null() {
        let accounts = json!([{"id": "a-1", "provider": "claude", "label": "work"}]);
        let args = args(&["account=work", "pool=none", "agent=codex"]);
        let only = wanted(&args.only).unwrap();
        let params = params(args, only, &accounts, &Value::Null).unwrap();
        assert_eq!(
            params["only"],
            json!({"account": "a-1", "pool": null, "agent": "codex"})
        );
        assert_eq!(
            (&params["by"], &params["since"]),
            (&json!("chat"), &json!("2026-12-01"))
        );
        assert!(params.get("until").is_none());
    }

    #[test]
    fn what_cannot_be_meant_is_refused_with_what_to_type() {
        for (only, says) in [
            (&["codex"][..], "--only agent=codex"),
            (&["colour=red"], "not one of person"),
            (&["agent="], "names nothing"),
            (&["agent=claude", "agent=codex"], "once"),
        ] {
            let error = wanted(&args(only).only).unwrap_err();
            assert!(
                error.user_message().contains(says),
                "{}",
                error.user_message()
            );
        }
        let args = args(&["account=wrok"]);
        let only = wanted(&args.only).unwrap();
        let error = params(args, only, &json!([]), &Value::Null).unwrap_err();
        assert!(error.user_message().contains("account list"));
    }
}
