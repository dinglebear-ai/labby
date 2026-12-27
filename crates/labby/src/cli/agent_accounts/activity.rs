//! `labby auth account activity`: how agent chats went, and what runs now.

use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, ValueEnum};
use serde_json::{Value, json};

use super::{SERVICE, ToolError};
use crate::cli::helpers::run_action_command;
use crate::dispatch::agent_host::activity::{NOW, REPORT, for_people};
use crate::live_gateway::LiveGateway;
use crate::output::OutputFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SplitBy {
    Agent,
    Account,
    Model,
    Person,
}

impl SplitBy {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Account => "account",
            Self::Model => "model",
            Self::Person => "person",
        }
    }
}

#[derive(Debug, Args)]
pub struct ActivityArgs {
    /// Show what runs now, those that wait for you first, and not the past.
    #[arg(long, conflicts_with_all = ["by", "since", "until"])]
    pub now: bool,
    /// What to split the turns by.
    #[arg(long, value_enum, default_value_t = SplitBy::Agent)]
    pub by: SplitBy,
    /// Count turns that started since this time or day, such as 2026-12-25; the last 7 days when left out.
    #[arg(long, value_name = "TIME")]
    pub since: Option<String>,
    /// Count turns that started before this time or day; now when left out.
    #[arg(long, value_name = "TIME")]
    pub until: Option<String>,
    /// Show everyone's chats, not only yours. Needs an administrator.
    #[arg(long)]
    pub everyone: bool,
    /// Add your chats on the linked Labbys and devices you are signed in to.
    #[arg(long)]
    pub linked: bool,
}

pub async fn run(args: ActivityArgs, live: LiveGateway, format: OutputFormat) -> Result<ExitCode> {
    let (action, params) = request(args);
    let send = |action: String, params: Value| async move {
        let answer = live
            .dispatch_agent_host_action(&action, params)
            .await
            .map_err(|error| match error.kind() {
                "unknown_action" => ToolError::Sdk {
                    sdk_kind: "not_found".into(),
                    message: format!(
                        "The Labby at {} is too old to record activity. Update it with `labby host update`.",
                        live.server_url()
                    ),
                },
                _ => error,
            })?;
        Ok(if format.is_json() {
            answer
        } else {
            for_people(&action, &answer)
        })
    };
    run_action_command(SERVICE, action.to_owned(), params, format, send).await
}

fn request(args: ActivityArgs) -> (&'static str, Value) {
    let mut params = json!({"everyone": args.everyone, "linked": args.linked});
    if args.now {
        return (NOW, params);
    }
    params["by"] = args.by.as_str().into();
    for (key, value) in [("since", args.since), ("until", args.until)] {
        if let Some(value) = value {
            params[key] = value.into();
        }
    }
    // Days then begin where the caller is, and not where the server is.
    if let Some(name) = jiff::tz::TimeZone::system().iana_name() {
        params["time_zone"] = name.into();
    }
    (REPORT, params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_asks_for_no_time_and_a_report_for_the_time_given() {
        let args = |now| ActivityArgs {
            now,
            by: SplitBy::Account,
            since: (!now).then(|| "2026-12-01".into()),
            until: None,
            everyone: false,
            linked: true,
        };
        let (action, params) = request(args(true));
        assert_eq!(action, NOW);
        assert_eq!(params, json!({"everyone": false, "linked": true}));
        let (action, params) = request(args(false));
        assert_eq!(action, REPORT);
        assert_eq!(
            (&params["by"], &params["since"]),
            (&json!("account"), &json!("2026-12-01"))
        );
        assert!(params.get("until").is_none());
    }
}
