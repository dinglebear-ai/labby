//! Shared helpers for thin CLI dispatch shims.

use std::future::Future;
use std::io::IsTerminal;
use std::process::ExitCode;

use anyhow::Result;
use dialoguer::Confirm;
use serde_json::Value;

use labby_primitives::action::ActionSpec;

use crate::dispatch::error::ToolError;
use crate::output::theme::CliTheme;

tokio::task_local! {
    /// Invocation-local prompting policy; never changes the process environment.
    pub(crate) static INTERACTIVE: bool;
    /// Correlates finite multi-outcome responses with the existing CLI audit span.
    pub(crate) static REQUEST_ID: String;
}

/// Prompts require a terminal and an invocation that permits interactive input.
pub fn interactive_allowed() -> bool {
    INTERACTIVE.try_with(|enabled| *enabled).unwrap_or(true)
        && std::io::stdin().is_terminal()
        && std::io::stderr().is_terminal()
}

/// The person declined a confirmation. Callers ask before they send or change
/// anything, so the failure says that nothing happened.
pub(crate) fn cancelled_by_user(what: &str) -> ToolError {
    use labby_runtime::agent_error::{
        AgentErrorOrigin, AgentRecoveryAction, AgentRecoveryAdvice, AgentSameArgumentsRetry,
        AgentSideEffectRisk,
    };
    ToolError::contract(
        "cancelled",
        format!("You cancelled {what}. Nothing was changed."),
        serde_json::Map::new(),
        Some(AgentErrorOrigin::Policy),
        Some(AgentRecoveryAdvice {
            action: AgentRecoveryAction::DoNotRetry,
            same_arguments: AgentSameArgumentsRetry::Never,
            guidance: "Run the command again only if you still want it.".to_string(),
            retry_after_ms: None,
        }),
        Some(AgentSideEffectRisk::NoneExpected),
    )
}

/// Mask secret-shaped words in one stdio command or argument.
///
/// The canonical scrub joins words with single spaces, so text it finds nothing
/// in is returned as written: a multi-line or padded argument stays exact.
fn redact_stdio_word(text: &str) -> String {
    let scrubbed = labby_runtime::redact::redact_secret_like_segments(text);
    let unchanged = scrubbed == text.split_whitespace().collect::<Vec<_>>().join(" ");
    if unchanged { text.to_owned() } else { scrubbed }
}

/// Mask the login and secret query values of one address, whatever its scheme.
///
/// An SSH login name is part of how the address works, not a secret, so only
/// an SSH password is masked. Text that is no URL, such as `git@host:path`, is
/// returned as written.
fn redact_address(text: &str) -> String {
    match text.split_once("://") {
        None => text.to_owned(),
        Some((scheme, _)) if scheme.ends_with("ssh") => redact_stdio_word(text),
        Some(_) => labby_runtime::redact::redact_url(text),
    }
}

/// Adapt structured CLI values to the canonical redactors.
///
/// Upstream fields get the same masking as the gateway's own upstream view:
/// `args`/`argv` lose sensitive flag values and bare secrets, `command` loses
/// bare secrets, and `url`/`agent_host_url` lose credentials and secret query
/// values.
#[must_use]
pub fn diagnostic_value(value: &Value, max_bytes: usize) -> Value {
    fn redact_arguments(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    if key == "args" || key == "argv" {
                        if let Some(values) = value
                            .as_array()
                            .filter(|values| values.iter().all(Value::is_string))
                        {
                            let arguments = values
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect::<Vec<_>>();
                            *value = labby_runtime::redact::redact_stdio_args(&arguments)
                                .iter()
                                .map(|argument| redact_stdio_word(argument))
                                .collect();
                            continue;
                        }
                    }
                    if let Some(text) = value.as_str() {
                        if key == "command" {
                            *value = redact_stdio_word(text).into();
                        } else if key == "url" || key == "agent_host_url" {
                            *value = redact_address(text).into();
                        }
                        continue;
                    }
                    redact_arguments(value);
                }
            }
            Value::Array(values) => {
                for value in values {
                    redact_arguments(value);
                }
            }
            _ => {}
        }
    }
    let mut value = value.clone();
    redact_arguments(&mut value);
    labby_runtime::redact::redact_trace_value(&value, max_bytes)
}

/// Build a bounded, redacted preview. This function never dispatches an operation.
#[must_use]
pub fn dry_run_value(service: &str, action: &str, params: &Value) -> Value {
    serde_json::json!({
        "ok": true,
        "dry_run": true,
        "executed": false,
        "service": service,
        "action": action,
        "side_effects": "none_expected",
        "params": diagnostic_value(params, 16 * 1024),
    })
}

/// Render a safe preview in the requested output format.
pub fn print_dry_run(
    service: &str,
    action: &str,
    params: &Value,
    format: OutputFormat,
) -> Result<()> {
    print_dry_run_on(None, service, action, params, format)
}

/// [`print_dry_run`] for a command whose destination is a Labby server: the
/// preview names the server that would be changed.
pub fn print_dry_run_on(
    server: Option<&str>,
    service: &str,
    action: &str,
    params: &Value,
    format: OutputFormat,
) -> Result<()> {
    let mut preview = dry_run_value(service, action, params);
    if let Some(server) = server {
        preview["server"] = server.into();
    }
    if format.is_json() {
        return print(&preview, format);
    }
    use std::io::Write as _;
    let theme = CliTheme::from_context(format.render_context());
    writeln!(std::io::stdout().lock(), "{} {}", theme.warn("[dry-run]"),
        theme.muted(format!("would dispatch {service} action `{action}`{}; no operation was executed. Redacted parameters: {}", on_server(server), preview["params"])))?;
    Ok(())
}

fn on_server(server: Option<&str>) -> String {
    server.map_or_else(String::new, |server| {
        format!(" on the Labby server {server}")
    })
}

fn confirmation_prompt(server: Option<&str>, service: &str, action: &str) -> String {
    format!(
        "{service} action `{action}`{} is destructive. Continue?",
        on_server(server)
    )
}

use crate::output::{OutputFormat, print};

/// Run an action-style CLI command and emit the canonical dispatch log shape.
pub fn run_action_command<F, Fut>(
    service: &'static str,
    action: String,
    params: Value,
    format: OutputFormat,
    dispatch: F,
) -> impl Future<Output = Result<ExitCode>>
where
    F: FnOnce(String, Value) -> Fut,
    Fut: Future<Output = Result<Value, ToolError>>,
{
    // Keep the complete action future out of each command arm's poll frame.
    // These adapters run once per invocation; one allocation avoids stacking
    // copies of the dispatch state on Windows' small main-thread stack.
    Box::pin(async move {
        let start = std::time::Instant::now();
        let result = dispatch(action.clone(), params).await;
        let elapsed_ms = start.elapsed().as_millis();

        match &result {
            Ok(_) => tracing::info!(surface = "cli", service, action, elapsed_ms, "dispatch ok"),
            Err(e) if e.is_internal() => tracing::error!(
                surface = "cli",
                service,
                action,
                elapsed_ms,
                kind = e.kind(),
                "dispatch error"
            ),
            Err(e) => tracing::warn!(
                surface = "cli",
                service,
                action,
                elapsed_ms,
                kind = e.kind(),
                "dispatch error"
            ),
        }

        let value = result.map_err(anyhow::Error::new)?;
        print(&value, format)?;
        Ok(ExitCode::SUCCESS)
    })
}

/// Run an action-style CLI command with destructive confirmation support.
pub async fn run_confirmable_action_command<F, Fut>(
    service: &'static str,
    actions: &[ActionSpec],
    action: String,
    params: Value,
    yes: bool,
    format: OutputFormat,
    dispatch: F,
) -> Result<ExitCode>
where
    F: FnOnce(String, Value) -> Fut,
    Fut: Future<Output = Result<Value, ToolError>>,
{
    run_confirmable_action_command_on(
        None, service, actions, action, params, yes, format, dispatch,
    )
    .await
}

/// [`run_confirmable_action_command`] for a command whose destination is a
/// Labby server: the question and its refusal name the server.
#[allow(clippy::too_many_arguments)]
pub async fn run_confirmable_action_command_on<F, Fut>(
    server: Option<&str>,
    service: &'static str,
    actions: &[ActionSpec],
    action: String,
    params: Value,
    yes: bool,
    format: OutputFormat,
    dispatch: F,
) -> Result<ExitCode>
where
    F: FnOnce(String, Value) -> Fut,
    Fut: Future<Output = Result<Value, ToolError>>,
{
    if !yes
        && actions
            .iter()
            .any(|spec| spec.name == action && spec.destructive)
    {
        if !interactive_allowed() {
            tracing::warn!(
                surface = "cli",
                service,
                action,
                "destructive action blocked: non-interactive stdin, pass -y"
            );
            return Err(ToolError::Sdk {
                sdk_kind: "confirmation_required".to_string(),
                message: format!("Action `{action}`{} was not executed because interactive confirmation is disabled. Review its effects and pass --yes to confirm.", on_server(server)),
            }.into());
        }
        let confirmed = Confirm::new()
            .with_prompt(confirmation_prompt(server, service, &action))
            .default(false)
            .interact()
            .map_err(|e| anyhow::anyhow!("failed to read confirmation: {e}"))?;
        if !confirmed {
            tracing::info!(
                surface = "cli",
                service,
                action,
                "destructive action aborted by user"
            );
            return Err(cancelled_by_user(&format!("`{action}`")).into());
        }
    }
    run_action_command(service, action, params, format, dispatch).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tracing_subscriber::{EnvFilter, fmt, prelude::*};

    use super::*;
    use crate::test_support::{SharedBuf, captured_logs};

    #[test]
    fn action_command_logs_cli_success_shape() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::new("labby=info"))
            .with(
                fmt::layer()
                    .json()
                    .with_writer(buf.clone())
                    .with_ansi(false)
                    .without_time(),
            );

        let _guard = tracing::subscriber::set_default(subscriber);
        crate::test_support::rebuild_tracing_interest_cache();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            run_action_command(
                "unifi",
                "sites.list".to_string(),
                json!({}),
                OutputFormat::from_json_flag(
                    true,
                    crate::output::ColorPolicy::Auto,
                    crate::output::RenderEnv::stdout(),
                ),
                |_action, _params| async { Ok(json!({"ok": true})) },
            )
            .await
            .unwrap();
        });

        drop(_guard);
        let logs = captured_logs(&buf);
        assert!(logs.contains("\"surface\":\"cli\""));
        assert!(logs.contains("\"service\":\"unifi\""));
        assert!(logs.contains("\"action\":\"sites.list\""));
        assert!(logs.contains("\"elapsed_ms\""));
    }

    #[test]
    fn a_declined_confirmation_reports_a_cancellation_without_side_effects() {
        let error = cancelled_by_user("`gateway.remove`").to_agent_value();
        assert_eq!(error["kind"], "cancelled");
        assert_eq!(
            error["message"],
            "You cancelled `gateway.remove`. Nothing was changed."
        );
        assert_eq!(error["origin"], "policy");
        assert_eq!(error["side_effects"], "none_expected");
        assert_eq!(error["recovery"]["action"], "do_not_retry");
        assert_eq!(error["recovery"]["same_arguments"], "never");
    }

    #[test]
    fn action_command_logs_cli_failure_kind() {
        let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::new("labby=warn"))
            .with(
                fmt::layer()
                    .json()
                    .with_writer(buf.clone())
                    .with_ansi(false)
                    .without_time(),
            );

        let _guard = tracing::subscriber::set_default(subscriber);
        crate::test_support::rebuild_tracing_interest_cache();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let err = run_action_command(
                "bytestash",
                "snippets.get".to_string(),
                json!({}),
                OutputFormat::from_json_flag(
                    true,
                    crate::output::ColorPolicy::Auto,
                    crate::output::RenderEnv::stdout(),
                ),
                |_action, _params| async {
                    Err(ToolError::MissingParam {
                        message: "missing required parameter `id`".into(),
                        param: "id".into(),
                    })
                },
            )
            .await
            .unwrap_err();
            assert_eq!(
                err.downcast_ref::<ToolError>()
                    .expect("typed dispatch error")
                    .kind(),
                "missing_param"
            );
        });

        drop(_guard);
        let logs = captured_logs(&buf);
        assert!(logs.contains("\"surface\":\"cli\""));
        assert!(logs.contains("\"service\":\"bytestash\""));
        assert!(logs.contains("\"action\":\"snippets.get\""));
        assert!(logs.contains("\"kind\":\"missing_param\""));
    }

    #[test]
    fn confirmation_names_the_server_it_reaches() {
        assert_eq!(
            confirmation_prompt(None, "snippets", "snippets.remove"),
            "snippets action `snippets.remove` is destructive. Continue?"
        );
        assert_eq!(
            confirmation_prompt(Some("http://labby.test/"), "snippets", "snippets.remove"),
            "snippets action `snippets.remove` on the Labby server http://labby.test/ is destructive. Continue?"
        );
    }

    #[test]
    fn previews_are_bounded_and_redact_nested_credentials_and_stdio_arguments() {
        let params = serde_json::json!({"spec": {
            "name":"test-server", "token":"unique-bearer-secret",
            "args":["--password", "unique-password-secret", "--verbose"],
            "url":"https://example.invalid/mcp?api_key=unique-query-secret"
        }});
        let preview = dry_run_value("gateway", "gateway.add", &params);
        let output = serde_json::to_string(&preview).unwrap();
        for secret in [
            "unique-bearer-secret",
            "unique-password-secret",
            "unique-query-secret",
        ] {
            assert!(!output.contains(secret), "preview leaked a credential");
        }
        assert_eq!(preview["executed"], false);
        assert_eq!(preview["side_effects"], "none_expected");
        assert!(output.contains("test-server"));
        assert_eq!(
            params["spec"]["token"], "unique-bearer-secret",
            "redaction must not mutate dispatch input"
        );
    }

    #[test]
    fn previews_mask_bare_secrets_in_stdio_commands_and_keep_other_arguments_exact() {
        let script = "set -e\n  exec   server --port 80";
        let params = serde_json::json!({
            "command": "env postgres://user:unique-command-password@db/app",
            "argv": ["glpat-uniqueArgvToken1234567"],
            "args": [
                "postgres://user:unique-database-password@db/app",
                "--dsn=mysql://user:unique-flag-password@db/app",
                "sk-ant-api03-uniqueProviderKey",
                "ghp_uniqueGithubToken",
                "",
                script,
            ],
        });
        let preview = diagnostic_value(&params, 16 * 1024);
        assert!(!preview.to_string().contains("unique"), "{preview}");
        assert_eq!(preview["command"], "env [REDACTED]db/app");
        assert_eq!(
            preview["args"],
            json!([
                "[REDACTED]db/app",
                "--dsn=[REDACTED]db/app",
                "[REDACTED]",
                "[REDACTED]",
                "",
                script,
            ])
        );
    }

    #[test]
    fn previews_mask_credentials_in_websocket_addresses() {
        let params = serde_json::json!({
            "url": "wss://user:unique-password@example.invalid/mcp?token=unique-token&page=2",
            "agent_host_url": "ws://user:unique-password@example.invalid/v1/agent-host",
        });
        assert_eq!(
            diagnostic_value(&params, 16 * 1024),
            json!({
                "url": "wss://example.invalid/mcp?token=[redacted]&page=2",
                "agent_host_url": "ws://example.invalid/v1/agent-host",
            })
        );
        for exact in [
            "example.invalid/mcp",
            "git@example.invalid:team/skills.git",
            "ssh://git@example.invalid/team/skills.git",
        ] {
            let params = serde_json::json!({"url": exact});
            assert_eq!(diagnostic_value(&params, 1024), params);
        }
        assert_eq!(
            diagnostic_value(
                &serde_json::json!({"url": "ssh://git:unique-password@example.invalid/skills"}),
                1024
            ),
            json!({"url": "[REDACTED]example.invalid/skills"})
        );
    }
}
