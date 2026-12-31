//! `labby auth account`: the caller's Claude and Codex accounts for agent
//! sessions, on the selected server.
//!
//! The daemon files accounts under the signed-in caller, so every command goes
//! to it and none falls back to local state. Signing in happens in the
//! caller's browser: the server runs the agent program's own login and hands
//! out the link. The code Claude's page shows, or a token given instead, is
//! typed into a hidden prompt or read from standard input, never taken from
//! argv, and never printed.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

use super::helpers::{interactive_allowed, run_action_command, run_confirmable_action_command};
use crate::config::LabConfig;
use crate::dispatch::agent_host::{ACTIONS, SERVICE};
use crate::dispatch::error::ToolError;
use crate::live_gateway::{self, LiveGateway};
use crate::output::OutputFormat;

mod activity;
mod pools;
mod relay;
mod tokens;

/// Largest token read from standard input, above the largest the daemon takes.
const MAX_TOKEN_INPUT_BYTES: u64 = 16 * 1024;
/// The longest one call takes: the server gives Claude a minute to check a
/// code.
const CALL_LIMIT: Duration = Duration::from_secs(90);
/// The server ends a sign-in after 15 minutes and answers each wait within 20
/// seconds, so this many waits outlast it.
const MAX_WAITS: usize = 60;
/// Between waits, should the server answer one at once.
const WAIT_PAUSE: Duration = Duration::from_secs(1);

#[derive(Debug, Args)]
pub struct AccountArgs {
    #[command(subcommand)]
    pub command: AccountCommand,
}

#[derive(Debug, Subcommand)]
pub enum AccountCommand {
    /// List your accounts, defaults first. Tokens are never shown.
    List,
    /// Add a Claude or Codex account by signing in to it in your browser.
    ///
    /// Prints a link to open on any device. Claude's page ends with a code to
    /// paste here; Codex shows a one-time code to type on its page. The server
    /// runs the agent program's own login (`claude setup-token`, `codex
    /// login`), so that program must be installed there.
    ///
    /// With `--machine-login` there is no sign-in: the account is the login the
    /// server's machine already has.
    ///
    /// Accounts belong to whoever is signed in, so use the same sign-in here
    /// (`labby auth login`) as in the client that starts the sessions.
    Add(AddArgs),
    /// Sign in again to an account you have, such as after its login expired.
    Login(AccountRef),
    /// Remove an account with its stored token or Codex login.
    ///
    /// Chats that are running go on with the login until their agent stops. After
    /// that none of the account's chats can go on. The history in a Codex account's
    /// folder goes with it. Claude keeps it, and Labby can no longer delete it
    /// there. The machine's own login stays signed in, and gets its chats back when
    /// it is added again.
    Remove(RemoveArgs),
    /// Use an account for its provider's sessions that name none.
    Default(AccountRef),
    /// Check whether a session can start under an account.
    Check(AccountRef),
    /// Show how much of its plan an account has used and when each limit resets.
    ///
    /// Codex is asked now, but not on the machine's own login. Claude reports its limits only while a chat runs,
    /// so for Claude these are the last ones reported.
    Usage(AccountRef),
    /// Show who used how many tokens in agent chats, by model, account, chat and more.
    ///
    /// Counts are what the agents report. A turn whose agent did not say is
    /// listed as unknown and not as zero.
    Tokens(tokens::TokensArgs),
    /// Show how agent chats went: turns, failures, times, tool calls and agent problems, or what runs now.
    Activity(activity::ActivityArgs),
    /// Group accounts of one provider, and pick the one new sessions run under.
    Pool(pools::PoolArgs),
    /// Use the accounts of one Labby on your other machines.
    Relay(relay::RelayArgs),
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
    /// Skip the browser sign-in. Claude: give a token from `claude setup-token`
    /// or an op://vault/item/field reference, typed into a hidden prompt or
    /// piped to standard input. Codex: prints the command to run on the server.
    #[arg(long)]
    pub no_browser: bool,
    /// Codex only: sign in with ChatGPT once for every machine the account is
    /// shared with. Labby then keeps and renews the login.
    #[arg(long, conflicts_with_all = ["no_browser", "machine_login"])]
    pub chatgpt: bool,
    /// Use the login the server's machine already has (`~/.claude`,
    /// `~/.codex`) instead of a new one. Its config.toml must name you under
    /// `[agent_host]` `machine_login_owners`.
    #[arg(long, conflicts_with = "no_browser")]
    pub machine_login: bool,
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
        .ok_or_else(daemon_unavailable)?
        .with_dispatch_timeout(CALL_LIMIT);
    if let AccountCommand::Tokens(args) = args.command {
        return tokens::run(args, live, format).await;
    }
    if let AccountCommand::Activity(args) = args.command {
        return activity::run(args, live, format).await;
    }
    // Asked before any prompt, so nobody types a token for a server that
    // would refuse it.
    let accounts = list_accounts(&live).await?;
    let (action, params, yes) = match args.command {
        AccountCommand::List => {
            let listed = |_, _| async move { Ok(accounts) };
            let action = "agent_host.accounts.list".to_owned();
            return run_action_command(SERVICE, action, json!({}), format, listed).await;
        }
        AccountCommand::Tokens(_) | AccountCommand::Activity(_) => unreachable!("handled above"),
        AccountCommand::Pool(args) => {
            return pools::run(args.command, live, &accounts, format).await;
        }
        AccountCommand::Relay(args) => {
            return relay::run(args.command, live, &accounts, format).await;
        }
        AccountCommand::Add(args) if !args.no_browser && !args.machine_login => {
            let mut params = json!({ "provider": args.provider.as_str(), "label": args.label });
            if args.chatgpt {
                params["method"] = Value::String("chatgpt".into());
            }
            let asks = args.chatgpt || args.provider == AccountProvider::Claude;
            return sign_in(live, asks, params, format).await;
        }
        AccountCommand::Login(wanted) => {
            let account = find_account(&accounts, &wanted)?;
            let asks = account["chatgpt"] == true || account["provider"] == "claude";
            let params = json!({ "account_id": account["id"] });
            return sign_in(live, asks, params, format).await;
        }
        AccountCommand::Add(args) => {
            let mut params = json!({ "provider": args.provider.as_str(), "label": args.label });
            if args.machine_login {
                params["machine_login"] = Value::Bool(true);
            } else if args.provider == AccountProvider::Claude {
                params["token"] = Value::String(read_token(live.server_url())?);
            }
            ("add", params, false)
        }
        AccountCommand::Remove(args) => {
            let account = find_account(&accounts, &args.account)?;
            if !args.yes && interactive_allowed() {
                eprintln!(
                    "Remove the {} account `{}` from {}{}.",
                    account["provider"].as_str().unwrap_or_default(),
                    account["label"].as_str().unwrap_or_default(),
                    live.server_url(),
                    removal_note(&account),
                );
            }
            ("remove", json!({ "account_id": account["id"] }), args.yes)
        }
        AccountCommand::Default(wanted) => (
            "set_default",
            json!({ "account_id": find_account(&accounts, &wanted)?["id"] }),
            false,
        ),
        AccountCommand::Usage(wanted) => (
            "usage",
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
        note_shared_token(&result);
        Ok(result)
    };
    run_confirmable_action_command(SERVICE, ACTIONS, action, params, yes, format, send).await
}

/// Sign an account in through the caller's browser and print the account. The
/// page can end with something that this `asks` for.
async fn sign_in(
    live: LiveGateway,
    asks: bool,
    params: Value,
    format: OutputFormat,
) -> Result<ExitCode> {
    // Said before a sign-in starts, since that stops one open in a browser.
    if asks && !interactive_allowed() {
        return Err(ToolError::InvalidParam {
            message: "The page ends with something to paste into a prompt, which --no-input, --json or a redirected terminal turns off. Run this in a terminal, or for Claude pipe a token with --no-browser. No account was changed.".into(),
            param: "code".into(),
        }
        .into());
    }
    let action = "agent_host.accounts.sign_in".to_owned();
    let send = |action: String, params: Value| async move {
        let started = live.dispatch_agent_host_action(&action, params).await?;
        let needs_code = started["needs_code"].as_bool().unwrap_or_default();
        eprintln!("{}", sign_in_steps(&started));
        let ask = if takes_address(&started) {
            ask_address
        } else {
            ask_code
        };
        let result = tokio::select! {
            result = finish_sign_in(&live, &started, needs_code.then_some(ask)) => result?,
            // Left alone, approving Codex's page later would still add the account.
            // The others ask for something, and at that prompt Ctrl-C ends the command.
            _ = tokio::signal::ctrl_c(), if !needs_code => {
                cancel_sign_in(&live, &started).await;
                return Err(ToolError::Sdk {
                    sdk_kind: "cancelled".into(),
                    message: "Stopped the sign-in. No account was changed.".into(),
                });
            }
        };
        note_shared_token(&result);
        Ok(result)
    };
    run_action_command(SERVICE, action, params, format, send).await
}

/// What to do in the browser, in words.
fn sign_in_steps(started: &Value) -> String {
    let url = started["url"].as_str().unwrap_or_default();
    match started["user_code"].as_str() {
        Some(code) => format!(
            "Open this link and sign in:\n\n  {url}\n\nType this code there:\n\n  {code}\n\nWaiting for you to approve it..."
        ),
        None if takes_address(started) => format!(
            "Open this link and allow Labby to use your ChatGPT plan:\n\n  {url}\n\nYour browser then ends on a page that does not load, which is right.\nCopy the whole address of that page and paste it here."
        ),
        None => format!(
            "Open this link and sign in:\n\n  {url}\n\nThe page then shows a code to paste here."
        ),
    }
}

/// Whether the sign-in ends with the address of a page: ChatGPT's for Codex.
fn takes_address(started: &Value) -> bool {
    started["provider"] == "codex" && started["needs_code"] == true
}

fn ask_code() -> Result<String, ToolError> {
    ask_hidden("Code (not shown)")
}

fn ask_address() -> Result<String, ToolError> {
    ask_hidden("Address (not shown)")
}

fn ask_hidden(prompt: &str) -> Result<String, ToolError> {
    dialoguer::Password::new()
        .with_prompt(prompt)
        .interact()
        .map_err(|error| ToolError::InvalidParam {
            message: format!("failed to read it: {error}"),
            param: "code".into(),
        })
}

/// Follow a sign-in to its end. With `ask`, each code it gives is handed over
/// until one is taken whole; without, the server is asked until the caller
/// approved.
async fn finish_sign_in(
    live: &LiveGateway,
    started: &Value,
    ask: Option<fn() -> Result<String, ToolError>>,
) -> Result<Value, ToolError> {
    let mut code = match ask {
        Some(ask) => Some(code_or_cancel(live, started, ask).await?),
        None => None,
    };
    for _ in 0..MAX_WAITS {
        let mut params = json!({ "sign_in_id": started["sign_in_id"] });
        if let Some(code) = code.take() {
            params["code"] = Value::String(code);
        }
        let answer = live
            .dispatch_agent_host_action("agent_host.accounts.sign_in_finish", params)
            .await;
        match (answer, ask) {
            (Ok(result), _) if result["status"] == "done" => return Ok(result),
            (Ok(_), None) => tokio::time::sleep(WAIT_PAUSE).await,
            (Ok(_), Some(ask)) => {
                eprintln!("There is no answer yet. Paste it again, or press Ctrl-C to stop.");
                code = Some(code_or_cancel(live, started, ask).await?);
            }
            (Err(error), Some(ask)) if matches!(error.kind(), "invalid_param" | "conflict") => {
                eprintln!("{}", error.user_message());
                code = Some(code_or_cancel(live, started, ask).await?);
            }
            (Err(error), _) => return Err(error),
        }
    }
    cancel_sign_in(live, started).await;
    Err(ToolError::Sdk {
        sdk_kind: "timeout".into(),
        message: "The sign-in was not finished in time. Run the command again.".into(),
    })
}

/// The code from the prompt; without one the server need not wait on.
async fn code_or_cancel(
    live: &LiveGateway,
    started: &Value,
    ask: fn() -> Result<String, ToolError>,
) -> Result<String, ToolError> {
    match ask() {
        Ok(code) => Ok(code),
        Err(error) => {
            cancel_sign_in(live, started).await;
            Err(error)
        }
    }
}

/// Stop a sign-in on the server. It ends by itself later if this fails.
async fn cancel_sign_in(live: &LiveGateway, started: &Value) {
    let params = json!({ "sign_in_id": started["sign_in_id"] });
    if let Err(error) = live
        .dispatch_agent_host_action("agent_host.accounts.sign_in_cancel", params)
        .await
    {
        tracing::warn!(kind = error.kind(), "could not cancel the sign-in");
    }
}

fn note_shared_token(result: &Value) {
    if belongs_to_shared_token(result) {
        eprintln!(
            "Note: this command used the server's shared token, so the account belongs to that token, not to you. For an account your own sign-in can use, remove this one, run `labby auth login --server URL` and add it again with --server URL."
        );
    }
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

/// What goes with an account, and what becomes of its chats.
fn removal_note(account: &Value) -> &'static str {
    if account["machine_login"] == true {
        ". That machine stays signed in. Chats that are running go on with the login until their agent stops. After that none of the account's chats can go on until you add this login again. Until then they cannot be deleted from the agent either"
    } else if account["provider"] == "codex" {
        ", with its stored login and the chat history in its folder. Chats that are running go on with the login until their agent stops, and Labby then deletes what they left. After that none of its chats can go on"
    } else {
        ", with its stored login. Chats that are running go on with the login until their agent stops. After that none of its chats can go on. Claude keeps their history, and Labby can no longer delete it there, also not after you add the login again"
    }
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
    let provider = wanted.provider.map(AccountProvider::as_str);
    find(accounts, &wanted.account, provider, "account")
}

/// The one of `listed`, accounts or pools, that `name` is the id or name of.
fn find<'a>(
    listed: &'a Value,
    name: &str,
    provider: Option<&str>,
    what: &str,
) -> Result<&'a Value, ToolError> {
    let named = |key: &str| -> Vec<&'a Value> {
        listed
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| {
                provider.is_none_or(|provider| item["provider"].as_str() == Some(provider))
                    && item[key].as_str() == Some(name.trim())
            })
            .collect()
    };
    let mut found = named("id");
    if found.is_empty() {
        found = named("label");
    }
    match found.as_slice() {
        [item] => Ok(item),
        [] => Err(ToolError::Sdk {
            sdk_kind: "not_found".into(),
            message: format!(
                "You have no{} agent {what} named `{name}` on this server. `labby auth account {}` shows yours.",
                provider
                    .map(|provider| format!(" {provider}"))
                    .unwrap_or_default(),
                if what == "pool" { "pool list" } else { "list" },
            ),
        }),
        _ => Err(ToolError::InvalidParam {
            message: format!(
                "`{name}` is both a Claude and a Codex {what}. Add --provider claude or --provider codex."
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
#[path = "agent_accounts"]
mod tests {
    mod regressions;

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
        for extra in [["--token", "x"], ["--no-browser", "x"], ["x", "y"]] {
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

    /// A server that answers each finish call with the next of `answers`.
    async fn sign_in_server(answers: Vec<(Value, u16, Value)>) -> wiremock::MockServer {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::body_json};

        let server = MockServer::start().await;
        for (params, status, answer) in answers {
            Mock::given(body_json(json!({
                "action": "agent_host.accounts.sign_in_finish",
                "params": params,
            })))
            .respond_with(ResponseTemplate::new(status).set_body_json(answer))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        }
        server
    }

    #[tokio::test]
    async fn a_code_claude_turns_down_is_asked_for_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        fn ask() -> Result<String, ToolError> {
            Ok(
                ["half", "slow#code", "half#whole"][ASKED.fetch_add(1, Ordering::SeqCst)]
                    .to_owned(),
            )
        }

        let done = json!({ "status": "done", "account": { "id": "id-1" } });
        let server = sign_in_server(vec![
            (
                json!({ "sign_in_id": "s-1", "code": "half" }),
                422,
                json!({ "kind": "invalid_param", "message": "not the whole code", "param": "params" }),
            ),
            (
                json!({ "sign_in_id": "s-1", "code": "slow#code" }),
                200,
                json!({ "status": "waiting" }),
            ),
            (
                json!({ "sign_in_id": "s-1", "code": "half#whole" }),
                200,
                done.clone(),
            ),
        ])
        .await;
        let live = live_gateway::tests::test_gateway(server.uri(), None);
        let started = json!({ "sign_in_id": "s-1", "needs_code": true });
        let result = finish_sign_in(&live, &started, Some(ask)).await.unwrap();
        assert_eq!(result, done);
    }

    #[tokio::test]
    async fn codex_is_asked_until_its_owner_approved() {
        let done = json!({ "status": "done", "account": { "id": "id-2" } });
        let waiting = json!({ "sign_in_id": "s-2" });
        let server = sign_in_server(vec![
            (waiting.clone(), 200, json!({ "status": "waiting" })),
            (waiting, 200, done.clone()),
        ])
        .await;
        let live = live_gateway::tests::test_gateway(server.uri(), None);
        let started = json!({ "sign_in_id": "s-2", "needs_code": false });
        let result = finish_sign_in(&live, &started, None).await.unwrap();
        assert_eq!(result, done);
    }

    #[test]
    fn the_steps_show_the_link_and_the_code_codex_wants() {
        let codex = json!({ "url": "https://codex.example/device", "user_code": "ABCD-12345" });
        let steps = sign_in_steps(&codex);
        assert!(steps.contains("https://codex.example/device") && steps.contains("ABCD-12345"));
        let claude = json!({ "url": "https://claude.example/authorize", "needs_code": true });
        assert!(sign_in_steps(&claude).contains("a code to paste here"));
        let chatgpt = json!({ "url": "https://openai.example/authorize", "provider": "codex", "needs_code": true });
        assert!(sign_in_steps(&chatgpt).contains("address of that page"));
    }

    #[test]
    fn a_token_is_refused_as_an_account_name() {
        assert!(refuse_token_as_name(" sk-ant-made-up").is_err());
        assert!(refuse_token_as_name("work").is_ok());
    }

    #[test]
    fn the_machines_login_is_asked_for_by_flag() {
        let add = ["labby", "auth", "account", "add", "codex", "here"];
        let cli = Cli::parse_from(add.into_iter().chain(["--machine-login"]));
        assert!(matches!(
            cli.command.into_operation(),
            Command::AgentAccounts(AccountArgs {
                command: AccountCommand::Add(AddArgs {
                    machine_login: true,
                    ..
                })
            })
        ));
        let both = add.into_iter().chain(["--machine-login", "--no-browser"]);
        assert!(Cli::try_parse_from(both).is_err());
    }
}
