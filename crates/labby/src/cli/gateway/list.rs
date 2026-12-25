use std::process::ExitCode;

use anyhow::Result;

use crate::cli::gateway::LazyGatewayManager;
use crate::config::LabConfig;
use crate::dispatch::gateway::view_models::{CapabilityObservationState, ServerView};
use crate::output::OutputFormat;

use crate::live_gateway as remote;

/// Said when the list was built from configuration instead of a daemon's
/// runtime, so nobody reads it as the state of a running gateway.
const LOCAL_LIST_NOTICE: &str = "No usable answer from a running Labby server. These are the configured servers, not their live status.";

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
    let (servers, live) = match fetch_servers(manager, config).await {
        Ok(fetched) => fetched,
        Err(err) => {
            return Err(anyhow::anyhow!(
                "{}",
                serde_json::to_string(&err).unwrap_or_else(|_| err.to_string())
            ));
        }
    };

    if format.is_json() {
        if !live {
            #[allow(clippy::print_stderr)]
            {
                eprintln!("{LOCAL_LIST_NOTICE}");
            }
        }
        #[allow(clippy::print_stdout)]
        {
            println!(
                "{}",
                serde_json::to_string_pretty(&servers).unwrap_or_else(|_| "[]".to_string())
            );
        }
        return Ok(ExitCode::SUCCESS);
    }

    render_gateway_list_human(&servers, live, format);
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
                message: "invalid gateway.list response from configured Labby server".to_string(),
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
    /// Ready to connect on first use, but nothing has tried yet.
    NotContacted,
    Disconnected,
    Disabled,
}

fn server_status(server: &ServerView) -> ServerStatus {
    if !server.enabled {
        ServerStatus::Disabled
    } else if !server.connected {
        ServerStatus::Disconnected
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
    let not_contacted = count(ServerStatus::NotContacted);
    if not_contacted > 0 {
        parts.push(format!("{not_contacted} not contacted yet"));
    }
    parts.push(format!(
        "{} disconnected",
        count(ServerStatus::Disconnected)
    ));
    parts.push(format!("{} disabled", count(ServerStatus::Disabled)));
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

#[allow(clippy::print_stdout)]
fn render_gateway_list_human(servers: &[ServerView], live: bool, format: OutputFormat) {
    use crate::output::theme::CliTheme;
    let theme = CliTheme::from_context(format.render_context());

    let total = servers.len();
    println!(
        "{} {}",
        theme.section(&format!("Lab Gateway · {total} servers")),
        theme.muted(status_counts(servers)),
    );
    if !live {
        println!("{}", theme.warn(LOCAL_LIST_NOTICE));
    }
    println!();

    if servers.is_empty() {
        println!("  {}", theme.muted("no servers configured"));
        return;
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
            ServerStatus::Disabled => theme.muted("⊘"),
            ServerStatus::Connected => theme.ok_badge(),
            ServerStatus::NotContacted => theme.muted("○"),
            ServerStatus::Disconnected => theme.warn_badge(),
        };

        let name_padded = format!("{:width$}", s.name, width = name_width);
        let name = match status {
            ServerStatus::Connected | ServerStatus::NotContacted => theme.primary(&name_padded),
            ServerStatus::Disabled => theme.muted(&name_padded),
            ServerStatus::Disconnected => theme.warn(&name_padded),
        };

        let transport_raw = s.config_summary.transport.as_deref().unwrap_or("—");
        let transport_padded = format!("{:width$}", transport_raw, width = transport_width);
        let transport = theme.tertiary(&transport_padded);

        let status_detail = if !s.enabled {
            theme.muted("disabled")
        } else if status == ServerStatus::NotContacted {
            theme.muted("not contacted yet")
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
            theme.secondary(&joined)
        } else {
            let msg = s
                .warnings
                .iter()
                .find(|w| !w.message.is_empty())
                .map(|w| one_line(&w.message))
                .unwrap_or_else(|| "not connected".to_string());
            theme.warn(&msg)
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

        println!("  {icon} {name}  {transport}  {status_detail}  {tail}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(value: serde_json::Value) -> ServerView {
        let mut base = serde_json::to_value(ServerView::default()).expect("default view");
        for (key, field) in value.as_object().expect("fields") {
            base[key] = field.clone();
        }
        serde_json::from_value(base).expect("server view")
    }

    #[test]
    fn a_server_nobody_contacted_is_not_counted_as_connected() {
        let warming = serde_json::json!([{"code": "catalog_warming", "message": "not yet"}]);
        let servers = vec![
            server(serde_json::json!({"enabled": true, "connected": true})),
            server(serde_json::json!({"enabled": true, "connected": true, "warnings": warming})),
            server(serde_json::json!({"enabled": true, "connected": false})),
            server(serde_json::json!({"enabled": false, "connected": false})),
        ];
        assert_eq!(
            servers.iter().map(server_status).collect::<Vec<_>>(),
            [
                ServerStatus::Connected,
                ServerStatus::NotContacted,
                ServerStatus::Disconnected,
                ServerStatus::Disabled,
            ]
        );
        assert_eq!(
            status_counts(&servers),
            "(1 connected, 1 not contacted yet, 1 disconnected, 1 disabled)"
        );
        assert_eq!(
            status_counts(&servers[..1]),
            "(1 connected, 0 disconnected, 0 disabled)"
        );
    }

    #[test]
    fn warning_text_is_cut_to_one_line_between_characters() {
        assert_eq!(one_line(" a\n b\t c "), "a b c");
        assert_eq!(one_line(&"é".repeat(80)), "é".repeat(80));
        assert_eq!(one_line(&"é".repeat(81)), format!("{}…", "é".repeat(80)));
    }
}
