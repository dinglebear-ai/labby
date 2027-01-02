use std::process::ExitCode;

use anyhow::Result;

use crate::cli::gateway::LazyGatewayManager;
use crate::config::LabConfig;
use crate::dispatch::gateway::view_models::{CapabilityObservationState, ServerView};
use crate::output::{OutputError, OutputFormat, write_line};

use crate::live_gateway as remote;

/// Said when the list was built from configuration instead of a daemon's
/// runtime, so nobody reads it as the state of a running gateway.
const LOCAL_LIST_NOTICE: &str =
    "Labby did not answer, so this is your saved list of servers, not how they are doing now.";

/// Render `gateway list` with a typed per-server layout instead of the generic
/// Value-shape table (which renders nested objects as `{N keys}` placeholders).
///
/// Format inspired by `claude mcp list` (status icon + one-line per server)
/// and `codex mcp list` (column alignment). JSON mode preserves the full
/// `ServerView` shape for downstream consumers.
///
/// Prefers the live `labby serve` daemon's runtime status (connected/tool
/// counts/pids reflect its actually-connected upstream pool) over the CLI's
/// own throwaway manager, which only lazily seeds connections and would
/// otherwise report everything as disconnected -- or spawn all upstreams
/// fresh just to answer this one read.
pub(super) async fn run_gateway_list(
    manager: &LazyGatewayManager<'_>,
    config: &LabConfig,
    format: OutputFormat,
) -> Result<ExitCode> {
    let (servers, live) = fetch_servers(manager, config).await?;

    if format.is_json() {
        write_line(serde_json::to_string_pretty(&servers).unwrap_or_else(|_| "[]".to_string()))?;
        if !live {
            #[allow(clippy::print_stderr)]
            {
                eprintln!("{LOCAL_LIST_NOTICE}");
            }
        }
        return Ok(ExitCode::SUCCESS);
    }

    render_gateway_list_human(&servers, live, format)?;
    Ok(ExitCode::SUCCESS)
}

/// The configured servers, and whether a running daemon reported them.
async fn fetch_servers(
    manager: &LazyGatewayManager<'_>,
    config: &LabConfig,
) -> Result<(Vec<ServerView>, bool), crate::dispatch::error::ToolError> {
    if let Some(live) = remote::detect(config, "cli").await? {
        let live = live.with_team_id(manager.team_id().map(str::to_owned));
        let value = live
            .dispatch_action("gateway.list", serde_json::json!({}))
            .await?;
        if let Ok(servers) = serde_json::from_value::<Vec<ServerView>>(value) {
            return Ok((servers, true));
        }
        if !live.allows_local_fallback() {
            return Err(crate::dispatch::error::ToolError::Sdk {
                sdk_kind: "decode_error".to_string(),
                message: "Labby's list of servers could not be read".to_string(),
            });
        }
        // Fall through to local dispatch if the live daemon's response
        // didn't parse as expected -- better to answer from local state than
        // to fail the whole command over a shape mismatch.
    }
    let manager = manager
        .get()
        .await
        .map_err(|e| crate::dispatch::error::ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to build local gateway manager: {e}"),
        })?;
    Ok((manager.list().await?, false))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ServerStatus {
    Connected,
    /// Connected, but it reported a problem.
    NeedsAttention,
    /// Ready to connect on first use, but nothing has tried yet.
    NotContacted,
    Offline,
    Off,
}

fn server_status(server: &ServerView) -> ServerStatus {
    if !server.enabled {
        ServerStatus::Off
    } else if !server.connected {
        ServerStatus::Offline
    } else if server
        .warnings
        .iter()
        .any(|warning| warning.code == "catalog_warming")
        && server
            .capability_observation
            .as_ref()
            .is_none_or(|observed| observed.tools.state == CapabilityObservationState::Unknown)
    {
        ServerStatus::NotContacted
    } else if server
        .warnings
        .iter()
        .any(|warning| warning.code != "catalog_warming")
    {
        ServerStatus::NeedsAttention
    } else {
        ServerStatus::Connected
    }
}

fn status_counts(servers: &[ServerView]) -> String {
    let count = |status| {
        servers
            .iter()
            .filter(|server| server_status(server) == status)
            .count()
    };
    let mut parts = vec![format!("{} connected", count(ServerStatus::Connected))];
    let attention = count(ServerStatus::NeedsAttention);
    if attention > 0 {
        let verb = if attention == 1 { "needs" } else { "need" };
        parts.push(format!("{attention} {verb} attention"));
    }
    let not_contacted = count(ServerStatus::NotContacted);
    if not_contacted > 0 {
        parts.push(format!("{not_contacted} not checked"));
    }
    parts.push(format!("{} offline", count(ServerStatus::Offline)));
    parts.push(format!("{} off", count(ServerStatus::Off)));
    format!("({})", parts.join(", "))
}

/// One bounded line for a warning, whatever the upstream put in it.
fn one_line(message: &str) -> String {
    const MAX_CHARS: usize = 80;
    let line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn render_gateway_list_human(
    servers: &[ServerView],
    live: bool,
    format: OutputFormat,
) -> Result<(), OutputError> {
    use crate::output::theme::CliTheme;
    let theme = CliTheme::from_context(format.render_context());

    let total = servers.len();
    write_line(format_args!(
        "{} {}",
        theme.section(&format!("Labby · {total} servers")),
        theme.muted(status_counts(servers)),
    ))?;
    if !live {
        write_line(theme.warn(LOCAL_LIST_NOTICE))?;
    }
    write_line("")?;

    if servers.is_empty() {
        return write_line(format_args!("  {}", theme.muted("no servers yet")));
    }

    let mut servers: Vec<&ServerView> = servers.iter().collect();
    servers.sort_by_key(|s| server_status(s));
    let servers = servers.as_slice();

    let name_width = servers
        .iter()
        .map(|s| s.name.chars().count())
        .max()
        .unwrap_or(0)
        .max(8);
    let transport_width = servers
        .iter()
        .filter_map(|s| s.config_summary.transport.as_deref())
        .map(|t| t.chars().count())
        .max()
        .unwrap_or(5)
        .max(5);

    for s in servers {
        let status = server_status(s);
        let icon = match status {
            ServerStatus::Off => theme.muted("⊘"),
            ServerStatus::Connected => theme.ok_badge(),
            ServerStatus::NotContacted => theme.muted("○"),
            ServerStatus::NeedsAttention => theme.warn_badge(),
            ServerStatus::Offline => theme.error_badge(),
        };

        let name_padded = format!("{:width$}", s.name, width = name_width);
        let name = match status {
            ServerStatus::Connected | ServerStatus::NotContacted => theme.primary(&name_padded),
            ServerStatus::Off => theme.muted(&name_padded),
            ServerStatus::NeedsAttention => theme.warn(&name_padded),
            ServerStatus::Offline => theme.error(&name_padded),
        };

        let transport_raw = s.config_summary.transport.as_deref().unwrap_or("—");
        let transport_padded = format!("{:width$}", transport_raw, width = transport_width);
        let transport = theme.tertiary(&transport_padded);

        let status_detail = if !s.enabled {
            theme.muted("off")
        } else if status == ServerStatus::NotContacted {
            theme.muted("not checked")
        } else if s.connected {
            let mut parts = Vec::new();
            if s.exposed_tool_count > 0 {
                parts.push(format!("🔧 {}", s.exposed_tool_count));
            }
            if s.exposed_prompt_count > 0 {
                parts.push(format!("💬 {}", s.exposed_prompt_count));
            }
            if s.exposed_resource_count > 0 {
                parts.push(format!("📦 {}", s.exposed_resource_count));
            }
            let joined = if parts.is_empty() {
                "connected".to_string()
            } else {
                parts.join(" · ")
            };
            let problem = s
                .warnings
                .iter()
                .find(|w| w.code != "catalog_warming" && !w.message.is_empty());
            match problem {
                Some(w) => format!(
                    "{}  {}",
                    theme.secondary(&joined),
                    theme.warn(&one_line(&w.message))
                ),
                None => theme.secondary(&joined),
            }
        } else {
            let msg = s
                .warnings
                .iter()
                .find(|w| !w.message.is_empty())
                .map(|w| one_line(&w.message))
                .unwrap_or_else(|| "offline".to_string());
            theme.error(&msg)
        };

        let location_raw = match s.config_summary.command.as_deref() {
            Some(command) if !command.is_empty() => {
                let mut line = command.to_string();
                if !s.config_summary.args.is_empty() {
                    line.push(' ');
                    line.push_str(&s.config_summary.args.join(" "));
                }
                Some(line)
            }
            _ => s
                .config_summary
                .target
                .as_deref()
                .filter(|t| !t.is_empty())
                .map(str::to_string),
        };
        let tail = match (location_raw, s.pid) {
            (Some(loc), Some(pid)) => theme.muted(format!("{loc} · pid {pid}")),
            (Some(loc), None) => theme.muted(loc),
            (None, Some(pid)) => theme.muted(format!("pid {pid}")),
            (None, None) => String::new(),
        };

        write_line(format_args!(
            "  {icon} {name}  {transport}  {status_detail}  {tail}"
        ))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
