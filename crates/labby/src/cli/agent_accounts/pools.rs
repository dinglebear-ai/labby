//! `labby auth account pool`: accounts of one provider under one name.

use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use super::{AccountProvider, SERVICE, ToolError, find};
use crate::cli::helpers::run_action_command;
use crate::live_gateway::LiveGateway;
use crate::output::OutputFormat;

#[derive(Debug, Args)]
pub struct PoolArgs {
    #[command(subcommand)]
    pub command: PoolCommand,
}

#[derive(Debug, Subcommand)]
pub enum PoolCommand {
    /// List your pools with their accounts and the active one.
    List,
    /// Group accounts in a pool. The first is the active one.
    Create(CreateArgs),
    /// Rename a pool, change its accounts, pick its active one, or have its chats move on at a limit.
    ///
    /// Otherwise sessions that already run stay on their account.
    Set(SetArgs),
    /// Remove a pool. Its accounts stay.
    Remove(PoolRef),
}

#[derive(Debug, Args)]
pub struct CreateArgs {
    /// Your name for the pool, unique per provider.
    pub label: String,
    /// The names or ids of its accounts, in order. An account is in one pool at most.
    #[arg(required = true)]
    pub accounts: Vec<String>,
    /// Tell apart Claude and Codex accounts with the same name.
    #[arg(long, value_enum)]
    pub provider: Option<AccountProvider>,
}

#[derive(Debug, Args)]
pub struct PoolRef {
    /// The pool's name or id.
    pub pool: String,
    /// Tell apart a Claude and a Codex pool with the same name.
    #[arg(long, value_enum)]
    pub provider: Option<AccountProvider>,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("change").required(true).multiple(true)))]
pub struct SetArgs {
    #[command(flatten)]
    pub pool: PoolRef,
    /// The account new sessions run under, by name or id.
    #[arg(long, group = "change")]
    pub active: Option<String>,
    /// All of its accounts, in order: repeat this for each.
    #[arg(long = "account", group = "change")]
    pub accounts: Vec<String>,
    /// A new name.
    #[arg(long, group = "change")]
    pub label: Option<String>,
    /// Whether a chat whose account reaches its limit moves to another account of the pool that has some left. Off in a new pool.
    #[arg(long, group = "change", value_name = "BOOL")]
    pub switch_at_limit: Option<bool>,
}

pub async fn run(
    command: PoolCommand,
    live: LiveGateway,
    accounts: &Value,
    format: OutputFormat,
) -> Result<ExitCode> {
    let pools = match command {
        PoolCommand::Create(_) => Value::Null,
        _ => {
            live.dispatch_agent_host_action("agent_host.pools.list", json!({}))
                .await?
        }
    };
    let (action, params) = request(command, &pools, accounts)?;
    let send = |action: String, params: Value| async move {
        if action == "agent_host.pools.list" {
            return Ok(pools);
        }
        live.dispatch_agent_host_action(&action, params).await
    };
    let action = format!("{SERVICE}.pools.{action}");
    run_action_command(SERVICE, action, params, format, send).await
}

/// The action and params for `command`, with every name turned into its id.
fn request(
    command: PoolCommand,
    pools: &Value,
    accounts: &Value,
) -> Result<(&'static str, Value), ToolError> {
    let ids = |names: &[String], provider: Option<&str>| {
        names
            .iter()
            .map(|name| Ok(find(accounts, name, provider, "account")?["id"].clone()))
            .collect::<Result<Vec<Value>, ToolError>>()
    };
    let find_pool = |wanted: &PoolRef| {
        let provider = wanted.provider.map(AccountProvider::as_str);
        find(pools, &wanted.pool, provider, "pool")
    };
    Ok(match command {
        PoolCommand::List => ("list", json!({})),
        PoolCommand::Create(args) => {
            let provider = args.provider.map(AccountProvider::as_str);
            let ids = ids(&args.accounts, provider)?;
            ("create", json!({ "label": args.label, "account_ids": ids }))
        }
        PoolCommand::Set(args) => {
            let pool = find_pool(&args.pool)?;
            let provider = pool["provider"].as_str();
            let mut params = json!({ "pool_id": pool["id"] });
            if let Some(label) = args.label {
                params["label"] = label.into();
            }
            if !args.accounts.is_empty() {
                params["account_ids"] = ids(&args.accounts, provider)?.into();
            }
            if let Some(active) = &args.active {
                params["active"] = find(accounts, active, provider, "account")?["id"].clone();
            }
            if let Some(switch) = args.switch_at_limit {
                params["switch_at_limit"] = switch.into();
            }
            ("update", params)
        }
        PoolCommand::Remove(wanted) => ("remove", json!({ "pool_id": find_pool(&wanted)?["id"] })),
    })
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;
    use crate::cli::agent_accounts::{AccountArgs, AccountCommand};
    use crate::cli::{Cli, Command};

    fn parse(line: &str) -> Option<PoolCommand> {
        let words = ["labby", "auth", "account", "pool"];
        let cli = Cli::try_parse_from(words.into_iter().chain(line.split(' '))).ok()?;
        match cli.command.into_operation() {
            Command::AgentAccounts(AccountArgs {
                command: AccountCommand::Pool(args),
            }) => Some(args.command),
            _ => None,
        }
    }

    #[test]
    fn names_become_ids() {
        let accounts = json!([
            {"id": "a-1", "provider": "claude", "label": "work"},
            {"id": "a-2", "provider": "codex", "label": "work"},
            {"id": "a-3", "provider": "claude", "label": "home"},
        ]);
        let pools = json!([
            {"id": "p-1", "provider": "claude", "label": "main"},
            {"id": "p-2", "provider": "codex", "label": "main"},
        ]);
        let ask = |line: &str| request(parse(line).unwrap(), &pools, &accounts);
        for (line, action, params) in [
            ("list", "list", json!({})),
            (
                "create all home work --provider claude",
                "create",
                json!({"label": "all", "account_ids": ["a-3", "a-1"]}),
            ),
            // The pool's provider tells which `work` is meant.
            (
                "set main --provider codex --active work",
                "update",
                json!({"pool_id": "p-2", "active": "a-2"}),
            ),
            (
                "set p-1 --account work --account home --label new",
                "update",
                json!({"pool_id": "p-1", "account_ids": ["a-1", "a-3"], "label": "new"}),
            ),
            (
                "set p-1 --switch-at-limit true",
                "update",
                json!({"pool_id": "p-1", "switch_at_limit": true}),
            ),
            ("remove p-2", "remove", json!({"pool_id": "p-2"})),
        ] {
            assert_eq!(ask(line).unwrap(), (action, params), "{line}");
        }
        assert_eq!(ask("create all work").unwrap_err().kind(), "invalid_param");
        let unknown = ask("remove nope").unwrap_err();
        assert_eq!(unknown.kind(), "not_found");
        assert!(unknown.to_string().contains("pool list"));
    }

    #[test]
    fn a_change_and_an_account_must_be_named() {
        assert!(parse("set main").is_none());
        assert!(parse("create main").is_none());
    }
}
