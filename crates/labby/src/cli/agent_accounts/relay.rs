//! `labby auth account relay`: use the accounts of one Labby on your other
//! machines.

use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

use super::{ACTIONS, AccountProvider, SERVICE, ToolError, find};
use crate::cli::helpers::{interactive_allowed, run_confirmable_action_command};
use crate::live_gateway::LiveGateway;
use crate::output::OutputFormat;

/// Longer than any join code with its address.
const MAX_CODE_BYTES: u64 = 4 * 1024;

#[derive(Debug, Args)]
pub struct RelayArgs {
    #[command(subcommand)]
    pub command: RelayCommand,
}

#[derive(Debug, Subcommand)]
pub enum RelayCommand {
    /// Show the machines that joined this server, and the Labby it joined.
    Status,
    /// On the main Labby: make a one-time code for another machine to join with.
    ///
    /// The code works for 10 minutes. The machine can then use the accounts
    /// you share.
    Invite(InviteArgs),
    /// On the main Labby: let your joined machines use an account or pool.
    Share(ShareArgs),
    /// On the main Labby: stop sharing an account or pool.
    Unshare(ShareArgs),
    /// On the main Labby: remove a machine. Its key stops working at once.
    Remove(RemoveArgs),
    /// On the other machine: join the main Labby with a code from `invite`.
    ///
    /// The code is typed into a hidden prompt or piped to standard input.
    Join(JoinArgs),
    /// On the other machine: choose whose settings it uses.
    Settings(SettingsArgs),
    /// On the other machine: leave the main Labby.
    Leave(LeaveArgs),
    /// On the other machine: try the connection again at once.
    Retry,
}

#[derive(Debug, Args)]
pub struct InviteArgs {
    /// Your name for the machine.
    pub machine: String,
    /// Also let the machine open chats on this Labby and on your other
    /// machines. A chat there can run any command, and so reach every account
    /// this Labby holds, shared or not.
    #[arg(long)]
    pub open_chats: bool,
}

#[derive(Debug, Args)]
pub struct ShareArgs {
    /// The name or id of the account or pool.
    pub account: String,
    /// Tell apart a Claude and a Codex one with the same name.
    #[arg(long, value_enum)]
    pub provider: Option<AccountProvider>,
    /// It is a pool's name, where an account has the same one.
    #[arg(long)]
    pub pool: bool,
}

#[derive(Debug, Args)]
pub struct RemoveArgs {
    /// The machine's name.
    pub machine: String,
    /// Skip the confirmation prompt.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct JoinArgs {
    /// Also add the main Labby as a trusted MCP upstream, including skills.
    /// Requires LABBY_PUBLIC_URL and LABBY_OAUTH_ENCRYPTION_KEY on this server.
    /// Restart and run `labby server auth login NAME` here after joining.
    /// Leaving the relay does not remove this separate OAuth connection.
    #[arg(long, value_name = "NAME", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    pub main_upstream: Option<String>,
    /// The main Labby's address, when the code does not hold it.
    #[arg(long)]
    pub url: Option<String>,
    /// Also let the main Labby, and the machines it lets do so, open chats on
    /// this machine. A chat can run any command here.
    #[arg(long)]
    pub open_chats: bool,
    /// Also take this server's shared settings from the main Labby from now on,
    /// as `relay settings main` does. They replace the ones here.
    #[arg(long)]
    pub follow_settings: bool,
}

#[derive(Debug, Args)]
pub struct SettingsArgs {
    #[arg(value_enum)]
    pub from: SettingsFrom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SettingsFrom {
    /// Those of the main Labby, also when they change there: offering ACP v2,
    /// when idle agents stop, Code Mode limits, MCP Apps, and upstream timeouts
    /// and reconnecting. Paths, ports, sign-ins, servers and schedules stay
    /// this machine's own.
    Main,
    /// Its own again, beginning with what they are now.
    Own,
}

#[derive(Debug, Args)]
pub struct LeaveArgs {
    /// Skip the confirmation prompt.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
}

pub async fn run(
    command: RelayCommand,
    live: LiveGateway,
    accounts: &Value,
    format: OutputFormat,
) -> Result<ExitCode> {
    let pools = match command {
        RelayCommand::Share(_) | RelayCommand::Unshare(_) => {
            live.dispatch_agent_host_action("agent_host.pools.list", json!({}))
                .await?
        }
        _ => Value::Null,
    };
    let yes = match &command {
        RelayCommand::Remove(args) => args.yes,
        RelayCommand::Leave(args) => args.yes,
        _ => false,
    };
    let main_upstream = match &command {
        RelayCommand::Join(args) => args.main_upstream.clone(),
        _ => None,
    };
    if main_upstream.is_some() {
        let status = live
            .dispatch_agent_host_action("agent_host.relay.status", json!({}))
            .await?;
        if status["can_add_oauth_upstream"] != true {
            return Err(ToolError::InvalidParam {
                param: "main_upstream".into(),
                message: "Before joining with --main-upstream, update this device's Labby, configure its LABBY_PUBLIC_URL and LABBY_OAUTH_ENCRYPTION_KEY and restart it. No code was used.".into(),
            }.into());
        }
    }
    let (action, params) = request(command, accounts, &pools, || read_code(live.server_url()))?;
    let action = format!("{SERVICE}.relay.{action}");
    let send = |action: String, params: Value| async move {
        let mut result = live.dispatch_agent_host_action(&action, params).await?;
        if let Some(name) = main_upstream {
            let add = main_upstream_params(&result, &name)?;
            live.dispatch_action("gateway.add", add).await.inspect_err(|_| {
                eprintln!("The relay joined successfully. Check the upstream separately before retrying. The join code is spent.");
            })?;
            result["main_upstream"] = json!({"name": name, "requires_sign_in": true});
            eprintln!(
                "Restart this device's Labby, then run `labby server auth login {name}` on this device to authorize the main gateway."
            );
        }
        if let Some(next) = next_step(&action, &result) {
            eprintln!("{next}");
        }
        Ok(result)
    };
    run_confirmable_action_command(SERVICE, ACTIONS, action, params, yes, format, send).await
}

fn main_upstream_params(result: &Value, name: &str) -> Result<Value, ToolError> {
    // Only the normalized address of the successful join, never the invite or key.
    let address = result["joined"]["url"].as_str().ok_or_else(|| {
        ToolError::internal_message(
            "The relay joined without reporting its address. No upstream was added.",
        )
    })?;
    Ok(json!({"spec": {
        "name": name, "url": format!("{address}/mcp"), "proxy_skills": true,
        "oauth": {"mode": "authorization_code_pkce", "scopes": ["lab"],
                  "registration": {"strategy": "dynamic"}}
    }}))
}

fn request(
    command: RelayCommand,
    accounts: &Value,
    pools: &Value,
    code: impl FnOnce() -> Result<String, ToolError>,
) -> Result<(&'static str, Value), ToolError> {
    let share = |args: ShareArgs, shared: bool| {
        let provider = args.provider.map(AccountProvider::as_str);
        let account = find(accounts, &args.account, provider, "account");
        let found = match account {
            Ok(found) if !args.pool => found,
            // Said of the account, unless a pool has the name.
            Err(error) if !args.pool && error.kind() != "not_found" => return Err(error),
            account => match find(pools, &args.account, provider, "pool") {
                Ok(found) => found,
                Err(error) if args.pool || error.kind() != "not_found" => return Err(error),
                Err(_) => account?,
            },
        };
        Ok(("share", json!({ "id": found["id"], "shared": shared })))
    };
    Ok(match command {
        RelayCommand::Status => ("status", json!({})),
        RelayCommand::Invite(args) => (
            "invite",
            json!({ "machine": args.machine, "accounts_only": !args.open_chats }),
        ),
        RelayCommand::Share(args) => return share(args, true),
        RelayCommand::Unshare(args) => return share(args, false),
        RelayCommand::Remove(args) => ("remove", json!({ "machine": args.machine })),
        RelayCommand::Join(args) => {
            let mut params = json!({ "code": code()?, "accounts_only": !args.open_chats });
            if let Some(url) = args.url {
                params["url"] = url.into();
            }
            if args.follow_settings {
                params["follow_settings"] = true.into();
            }
            ("join", params)
        }
        RelayCommand::Settings(args) => (
            "follow_settings",
            json!({ "follow": args.from == SettingsFrom::Main }),
        ),
        RelayCommand::Leave(_) => ("leave", json!({})),
        RelayCommand::Retry => ("retry", json!({})),
    })
}

/// What to do after `action`, in words.
fn next_step(action: &str, result: &Value) -> Option<String> {
    match action {
        "agent_host.relay.invite" => {
            let url = if result["needs_url"] == true {
                " --url https://THIS-LABBY"
            } else {
                ""
            };
            Some(format!(
                "On {}, run `labby auth account relay join{url}` within 10 minutes and paste the code. Anyone with the code can join as that machine, so do not post it.",
                result["machine"].as_str().unwrap_or("the other machine")
            ))
        }
        "agent_host.relay.join" if result["joined"]["state"] != "connected" => {
            let reason = result["joined"]["reason"]
                .as_str()
                .unwrap_or("it has not answered yet");
            Some(format!(
                "Joined, and not connected yet: {reason}. Labby keeps trying; `labby auth account relay status` shows how it goes."
            ))
        }
        "agent_host.relay.join" | "agent_host.relay.follow_settings" => {
            let settings = &result["joined"]["settings"];
            if settings["following"] != true {
                return None;
            }
            if let Some(problem) = settings["problem"].as_str() {
                return Some(format!(
                    "The main Labby's settings are not all used here: {problem}"
                ));
            }
            let late: Vec<_> = settings["needs_restart"].as_array()?.iter().collect();
            let late: Vec<_> = late.into_iter().filter_map(Value::as_str).collect();
            (!late.is_empty()).then(|| {
                format!(
                    "Restart this machine's Labby to use {} too.",
                    late.join(", ")
                )
            })
        }
        _ => None,
    }
}

/// The code from a hidden prompt, or from standard input when that is not a
/// terminal.
fn read_code(server: &str) -> Result<String, ToolError> {
    use std::io::{IsTerminal as _, Read as _};

    let failed = |message: String| ToolError::InvalidParam {
        message,
        param: "code".into(),
    };
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        if !interactive_allowed() {
            return Err(failed("The join code is typed into a prompt, which --no-input, --json or a redirected stderr turns off. Pipe it to standard input instead.".into()));
        }
        return dialoguer::Password::new()
            .with_prompt(format!("Join code for {server} (not shown)"))
            .interact()
            .map_err(|error| failed(format!("failed to read the code: {error}")));
    }
    let mut code = String::new();
    stdin
        .lock()
        .take(MAX_CODE_BYTES)
        .read_to_string(&mut code)
        .map_err(|error| failed(format!("failed to read the code: {error}")))?;
    if code.trim().is_empty() {
        return Err(failed("Standard input holds no join code.".into()));
    }
    Ok(code.trim().to_owned())
}

#[cfg(test)]
mod upstream_tests;

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;
    use crate::cli::agent_accounts::{AccountArgs, AccountCommand};
    use crate::cli::{Cli, Command};

    fn parse(line: &str) -> Option<RelayCommand> {
        let words = ["labby", "auth", "account", "relay"];
        let cli = Cli::try_parse_from(words.into_iter().chain(line.split(' '))).ok()?;
        match cli.command.into_operation() {
            Command::AgentAccounts(AccountArgs {
                command: AccountCommand::Relay(args),
            }) => Some(args.command),
            _ => None,
        }
    }

    fn ask(line: &str) -> Result<(&'static str, Value), ToolError> {
        let accounts = json!([
            {"id": "a-1", "provider": "claude", "label": "work"},
            {"id": "a-2", "provider": "codex", "label": "work"},
            {"id": "a-3", "provider": "claude", "label": "main"},
        ]);
        let pools = json!([
            {"id": "p-1", "provider": "claude", "label": "main"},
            {"id": "p-2", "provider": "claude", "label": "all"},
        ]);
        request(
            parse(line).unwrap(),
            &accounts,
            &pools,
            || Ok("code".into()),
        )
    }

    #[test]
    fn names_become_ids_and_actions() {
        for (line, action, params) in [
            ("status", "status", json!({})),
            (
                "invite laptop",
                "invite",
                json!({"machine": "laptop", "accounts_only": true}),
            ),
            (
                "invite laptop --open-chats",
                "invite",
                json!({"machine": "laptop", "accounts_only": false}),
            ),
            (
                "share work --provider codex",
                "share",
                json!({"id": "a-2", "shared": true}),
            ),
            ("share main", "share", json!({"id": "a-3", "shared": true})),
            (
                "share main --pool",
                "share",
                json!({"id": "p-1", "shared": true}),
            ),
            (
                "unshare all",
                "share",
                json!({"id": "p-2", "shared": false}),
            ),
            ("remove laptop", "remove", json!({"machine": "laptop"})),
            (
                "join --url https://labby.example",
                "join",
                json!({"code": "code", "accounts_only": true, "url": "https://labby.example"}),
            ),
            (
                "join --open-chats",
                "join",
                json!({"code": "code", "accounts_only": false}),
            ),
            (
                "join --follow-settings",
                "join",
                json!({"code": "code", "accounts_only": true, "follow_settings": true}),
            ),
            ("settings main", "follow_settings", json!({"follow": true})),
            ("settings own", "follow_settings", json!({"follow": false})),
            ("leave -y", "leave", json!({})),
            ("retry", "retry", json!({})),
        ] {
            assert_eq!(ask(line).unwrap(), (action, params), "{line}");
        }
        assert_eq!(ask("share work").unwrap_err().kind(), "invalid_param");
        let unknown = ask("share nope").unwrap_err();
        assert!(
            unknown
                .to_string()
                .contains("no agent account named `nope`"),
            "{unknown}"
        );
        // The code never comes from the command line.
        assert!(parse("join code").is_none());
    }

    #[test]
    fn the_next_step_is_said() {
        let invite = json!({"machine": "laptop", "needs_url": true});
        let said = next_step("agent_host.relay.invite", &invite).unwrap();
        assert!(
            said.contains("On laptop") && said.contains("--url"),
            "{said}"
        );
        let joined = json!({"joined": {"state": "waiting", "reason": "it is asleep"}});
        let said = next_step("agent_host.relay.join", &joined).unwrap();
        assert!(said.contains("it is asleep"), "{said}");
        let joined = json!({"joined": {"state": "connected"}});
        assert!(next_step("agent_host.relay.join", &joined).is_none());
        let after = |settings: Value| {
            let result = json!({"joined": {"state": "connected", "settings": settings}});
            next_step("agent_host.relay.follow_settings", &result)
        };
        let late = json!(["agent_host.idle_stop_minutes"]);
        let said = after(json!({"following": true, "problem": null, "needs_restart": late}));
        assert!(said.unwrap().contains("idle_stop_minutes"));
        let said = after(json!({"following": true, "problem": "too old", "needs_restart": []}));
        assert!(said.unwrap().contains("too old"));
        assert!(after(json!({"following": true, "problem": null, "needs_restart": []})).is_none());
        assert!(
            after(json!({"following": false, "problem": "old", "needs_restart": late})).is_none()
        );
    }
}
