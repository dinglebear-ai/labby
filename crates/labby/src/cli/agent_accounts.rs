//! `labby auth account`: the caller's Claude and Codex accounts for agent
//! sessions, on the selected server.
//!
//! The daemon files accounts under the signed-in caller, so every command goes
//! to it and none falls back to local state. A Claude token is typed into a
//! hidden prompt or read from standard input, never taken from argv, and never
//! printed.

use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

use super::helpers::{interactive_allowed, run_action_command, run_confirmable_action_command};
use crate::config::LabConfig;
use crate::dispatch::agent_host::{ACTIONS, SERVICE};
use crate::dispatch::error::ToolError;
use crate::live_gateway::{self, LiveGateway};
use crate::output::OutputFormat;

/// Largest token read from standard input, above the largest the daemon takes.
const MAX_TOKEN_INPUT_BYTES: u64 = 16 * 1024;

#[derive(Debug, Args)]
pub struct AccountArgs {
    #[command(subcommand)]
    pub command: AccountCommand,
}

#[derive(Debug, Subcommand)]
pub enum AccountCommand {
    /// List your accounts, defaults first. Tokens are never shown.
    List,
    /// Add a Claude or Codex account. Asks for a Claude token without showing it.
    ///
    /// Claude: run `claude setup-token` and paste what it prints, or give an
    /// op://vault/item/field reference. Without a terminal the token is read
    /// from standard input. Codex: prints the command that signs the account
    /// in; run it on the server's host.
    ///
    /// Accounts belong to whoever is signed in, so use the same sign-in here
    /// (`labby auth login`) as in the client that starts the sessions.
    Add(AddArgs),
    /// Remove an account with its stored token or Codex login.
    Remove(RemoveArgs),
    /// Use an account for its provider's sessions that name none.
    Default(AccountRef),
    /// Check whether a session can start under an account.
    Check(AccountRef),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AccountProvider {
    Claude,
    Codex,
}

impl AccountProvider {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

#[derive(Debug, Args)]
pub struct AddArgs {
    /// Which agent the account signs in to.
    #[arg(value_enum)]
    pub provider: AccountProvider,
    /// Your name for the account, unique per provider.
    pub label: String,
}

#[derive(Debug, Args)]
pub struct AccountRef {
    /// The account's name or id.
    pub account: String,
    /// Tell apart a Claude and a Codex account with the same name.
    #[arg(long, value_enum)]
    pub provider: Option<AccountProvider>,
}

#[derive(Debug, Args)]
pub struct RemoveArgs {
    #[command(flatten)]
    pub account: AccountRef,
    /// Skip the confirmation prompt.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
}

pub async fn run(args: AccountArgs, config: &LabConfig, format: OutputFormat) -> Result<ExitCode> {
    if let AccountCommand::Add(args) = &args.command {
        refuse_token_as_name(&args.label)?;
    }
    let live = live_gateway::detect(config, "cli")
        .await?
        .ok_or_else(daemon_unavailable)?;
    // Asked before any prompt, so nobody types a token for a server that
    // would refuse it.
    let accounts = list_accounts(&live).await?;
    let (action, params, yes) = match args.command {
        AccountCommand::List => {
            let listed = |_, _| async move { Ok(accounts) };
            let action = "agent_host.accounts.list".to_owned();
            return run_action_command(SERVICE, action, json!({}), format, listed).await;
        }
        AccountCommand::Add(args) => {
            let mut params = json!({ "provider": args.provider.as_str(), "label": args.label });
            if args.provider == AccountProvider::Claude {
                params["token"] = Value::String(read_token(live.server_url())?);
            }
            ("add", params, false)
        }
        AccountCommand::Remove(args) => {
            let account = find_account(&accounts, &args.account)?;
            if !args.yes && interactive_allowed() {
                eprintln!(
                    "Remove the {} account `{}` from {}, with its stored login.",
                    account["provider"].as_str().unwrap_or_default(),
                    account["label"].as_str().unwrap_or_default(),
                    live.server_url(),
                );
            }
            ("remove", json!({ "account_id": account["id"] }), args.yes)
        }
        AccountCommand::Default(wanted) => (
            "set_default",
            json!({ "account_id": find_account(&accounts, &wanted)?["id"] }),
            false,
        ),
        AccountCommand::Check(wanted) => (
            "check",
            json!({ "account_id": find_account(&accounts, &wanted)?["id"] }),
            false,
        ),
    };
    let action = format!("{SERVICE}.accounts.{action}");
    let send = |action: String, params: Value| async move {
        let result = live.dispatch_agent_host_action(&action, params).await?;
        if belongs_to_shared_token(&result) {
            eprintln!(
                "Note: this command used the server's shared token, so the account belongs to that token, not to you. For an account your own sign-in can use, remove this one, run `labby auth login --server URL` and add it again with --server URL."
            );
        }
        Ok(result)
    };
    run_confirmable_action_command(SERVICE, ACTIONS, action, params, yes, format, send).await
}

/// The caller's accounts on the server.
async fn list_accounts(live: &LiveGateway) -> Result<Value, ToolError> {
    live.dispatch_agent_host_action("agent_host.accounts.list", json!({}))
        .await
        .map_err(|error| match error.kind() {
            "route_not_found" => ToolError::Sdk {
                sdk_kind: "not_found".into(),
                message: format!(
                    "The Labby at {} does not run agent sessions, so it keeps no agent accounts.",
                    live.server_url()
                ),
            },
            _ => error,
        })
}

/// A token pasted where the name goes would be stored and listed in plain text.
fn refuse_token_as_name(label: &str) -> Result<()> {
    if label.trim().starts_with("sk-ant-") {
        return Err(token_error(
            "That is a token, not a name. Give the account a name; the token is asked for separately. This token may now be in your shell history, so make a new one.",
        ));
    }
    Ok(())
}

/// Whether an added account was filed under the server's static bearer token.
/// A person who signs in to the same server never sees it.
fn belongs_to_shared_token(added: &Value) -> bool {
    added["account"]["owner"].as_str() == Some(labby_auth::static_session::STATIC_BEARER_SUBJECT)
}

fn daemon_unavailable() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "daemon_unavailable".into(),
        message: "No Labby server could be reached, and agent accounts live on the server. Pass --server URL, sign in with `labby auth login --server URL`, or start one with `labby serve`.".into(),
    }
}

/// The listed account `wanted` names, by id or by its exact name.
fn find_account<'a>(accounts: &'a Value, wanted: &AccountRef) -> Result<&'a Value, ToolError> {
    let named = |key: &str| -> Vec<&'a Value> {
        accounts
            .as_array()
            .into_iter()
            .flatten()
            .filter(|account| {
                wanted
                    .provider
                    .is_none_or(|provider| account["provider"].as_str() == Some(provider.as_str()))
                    && account[key].as_str() == Some(wanted.account.trim())
            })
            .collect()
    };
    let mut found = named("id");
    if found.is_empty() {
        found = named("label");
    }
    match found.as_slice() {
        [account] => Ok(account),
        [] => Err(ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: format!(
                "You have no agent account named `{}` on this server. `labby auth account list` shows yours.",
                wanted.account
            ),
        }),
        _ => Err(ToolError::InvalidParam {
            message: format!(
                "`{}` is both a Claude and a Codex account. Add --provider claude or --provider codex.",
                wanted.account
            ),
            param: "provider".into(),
        }),
    }
}

/// A Claude token from a hidden prompt, or from standard input when that is
/// not a terminal.
fn read_token(server: &str) -> Result<String> {
    use std::io::{IsTerminal as _, Read as _};

    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        if !interactive_allowed() {
            return Err(token_error(
                "A Claude token is typed into a prompt, which --no-input, --json or a redirected stderr turns off. Pipe it to standard input instead.",
            ));
        }
        eprintln!("The token goes to {server}, which keeps it encrypted.");
        return Ok(dialoguer::Password::new()
            .with_prompt("Claude token (from `claude setup-token`; not shown)")
            .interact()
            .map_err(|error| anyhow::anyhow!("failed to read the token: {error}"))?);
    }
    let mut input = Vec::new();
    stdin
        .lock()
        .take(MAX_TOKEN_INPUT_BYTES + 1)
        .read_to_end(&mut input)
        .map_err(|error| anyhow::anyhow!("failed to read the token: {error}"))?;
    parse_token(&input)
}

fn parse_token(input: &[u8]) -> Result<String> {
    if input.len() as u64 > MAX_TOKEN_INPUT_BYTES {
        return Err(token_error("The token on standard input is too long."));
    }
    match std::str::from_utf8(input).map(str::trim) {
        Ok(token) if !token.is_empty() => Ok(token.to_owned()),
        _ => Err(token_error(
            "Standard input holds no token. Pipe the value `claude setup-token` prints.",
        )),
    }
}

fn token_error(message: &str) -> anyhow::Error {
    ToolError::InvalidParam {
        message: format!("{message} No account was added."),
        param: "token".into(),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;
    use crate::cli::{Cli, Command};

    fn wanted(account: &str, provider: Option<AccountProvider>) -> AccountRef {
        AccountRef {
            account: account.into(),
            provider,
        }
    }

    fn accounts() -> Value {
        json!([
            {"id": "id-1", "provider": "claude", "label": "work"},
            {"id": "id-2", "provider": "codex", "label": "work"},
            {"id": "id-3", "provider": "claude", "label": "home"},
        ])
    }

    #[test]
    fn an_account_is_found_by_name_or_id() {
        let accounts = accounts();
        assert_eq!(
            find_account(&accounts, &wanted("home", None)).unwrap()["id"],
            "id-3"
        );
        assert_eq!(
            find_account(&accounts, &wanted("id-2", None)).unwrap()["id"],
            "id-2"
        );
        assert_eq!(
            find_account(&accounts, &wanted("work", Some(AccountProvider::Codex))).unwrap()["id"],
            "id-2"
        );
    }

    #[test]
    fn an_unclear_account_name_is_refused() {
        let accounts = accounts();
        let both = find_account(&accounts, &wanted("work", None)).unwrap_err();
        assert_eq!(both.kind(), "invalid_param");
        let none = find_account(&accounts, &wanted("nope", None)).unwrap_err();
        assert_eq!(none.kind(), "not_found");
        let other = wanted("home", Some(AccountProvider::Codex));
        assert_eq!(
            find_account(&accounts, &other).unwrap_err().kind(),
            "not_found"
        );
    }

    #[test]
    fn an_account_added_with_the_shared_token_is_pointed_out() {
        let added = |owner: &str| json!({ "account": { "owner": owner } });
        assert!(belongs_to_shared_token(&added("static-bearer")));
        assert!(!belongs_to_shared_token(&added("a-person")));
        assert!(!belongs_to_shared_token(&accounts()));
    }

    #[test]
    fn a_piped_token_loses_its_newline_and_must_not_be_empty() {
        assert_eq!(parse_token(b"made-up-token\r\n").unwrap(), "made-up-token");
        assert!(parse_token(b" \n").is_err());
        assert!(parse_token(&[0xff, 0xfe]).is_err());
        assert!(parse_token(&vec![b'a'; 16 * 1024 + 1]).is_err());
    }

    #[test]
    fn a_token_is_never_an_argument() {
        for extra in [["--token", "x"], ["x", "y"]] {
            let args = ["labby", "auth", "account", "add", "claude", "home"];
            assert!(Cli::try_parse_from(args.into_iter().chain(extra)).is_err());
        }
        let cli = Cli::parse_from(["labby", "auth", "account", "add", "claude", "home"]);
        assert!(matches!(
            cli.command.into_operation(),
            Command::AgentAccounts(AccountArgs {
                command: AccountCommand::Add(AddArgs {
                    provider: AccountProvider::Claude,
                    ..
                }),
            })
        ));
    }

    /// Accounts are filed under the signed-in caller, so they go to the agent
    /// host's own route with that sign-in.
    #[tokio::test]
    async fn accounts_are_read_from_the_agent_host_route() {
        use wiremock::matchers::{body_partial_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/agent-host"))
            .and(header("authorization", "Bearer test-token"))
            .and(body_partial_json(
                json!({"action": "agent_host.accounts.list"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(accounts()))
            .expect(1)
            .mount(&server)
            .await;
        let live = live_gateway::tests::test_gateway(server.uri(), Some("test-token".to_owned()));
        assert_eq!(list_accounts(&live).await.unwrap(), accounts());
    }

    #[tokio::test]
    async fn a_server_without_agent_sessions_is_named_as_such() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

        let server = MockServer::start().await;
        Mock::given(path("/v1/agent-host"))
            .respond_with(
                ResponseTemplate::new(404)
                    .set_body_json(json!({"kind": "route_not_found", "message": "no such route"})),
            )
            .mount(&server)
            .await;
        let live = live_gateway::tests::test_gateway(server.uri(), None);
        let error = list_accounts(&live).await.unwrap_err();
        assert_eq!(error.kind(), "not_found");
        assert!(error.to_string().contains("does not run agent sessions"));
    }

    #[test]
    fn a_token_is_refused_as_an_account_name() {
        assert!(refuse_token_as_name(" sk-ant-made-up").is_err());
        assert!(refuse_token_as_name("work").is_ok());
    }
}
