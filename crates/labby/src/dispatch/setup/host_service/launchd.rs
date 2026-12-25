//! macOS status for the per-user LaunchAgent that `labby setup --role server
//! --deployment native` installs through `scripts/install-macos-service.sh`.
//!
//! The label honors the script's `LABBY_LAUNCHD_LABEL` override. The host,
//! port and `LABBY_HOME` come from the installed plist, because the script
//! passes `--host` and `--port` explicitly and those flags override the
//! configuration files.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{
    HostServiceStatus, check_ready_at, configured_local_port_at, run_command, run_command_capture,
};
use crate::dispatch::error::ToolError;

/// Must match the `service_label` default in `scripts/install-macos-service.sh`.
const LABEL: &str = "ai.dinglebear.labby";
/// `launchctl print` exit status for "Could not find service".
const LAUNCHCTL_NOT_FOUND: i32 = 113;

/// Read a top-level `key = value` line; nested blocks are indented further.
fn print_field<'a>(output: &'a str, key: &str) -> Option<&'a str> {
    output
        .lines()
        .filter(|line| line.starts_with('\t') && !line.starts_with("\t\t"))
        .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix(" = "))
        .map(str::trim)
}

/// Map `launchctl print` state to the systemd ActiveState vocabulary.
fn active_state(loaded: bool, state: Option<&str>, last_exit: Option<i32>) -> &'static str {
    match (loaded, state) {
        (true, Some("running")) => "active",
        (true, _) if last_exit.is_some_and(|code| code != 0) => "failed",
        (true, Some("spawn scheduled")) => "activating",
        _ => "inactive",
    }
}

/// Settings the installed agent runs with, read from its plist.
#[derive(Debug, Default, PartialEq, Eq)]
struct PlistSettings {
    host: Option<String>,
    port: Option<u16>,
    labby_home: Option<PathBuf>,
}

fn plist_settings(plist: &Value) -> PlistSettings {
    let arg = |flag: &str| {
        let args = plist["ProgramArguments"].as_array()?;
        let index = args.iter().position(|arg| arg == flag)?;
        args.get(index + 1)?.as_str().map(str::to_string)
    };
    PlistSettings {
        host: arg("--host"),
        port: arg("--port").and_then(|port| port.parse().ok()),
        labby_home: plist["EnvironmentVariables"]["LABBY_HOME"]
            .as_str()
            .map(PathBuf::from),
    }
}

/// A reachable address for the readiness probe: loopback for wildcard binds.
fn probe_host(bind: Option<&str>) -> String {
    match bind.map(str::trim) {
        None | Some("" | "0.0.0.0" | "::" | "[::]") => "127.0.0.1".to_string(),
        Some(host) if host.contains(':') && !host.starts_with('[') => format!("[{host}]"),
        Some(host) => host.to_string(),
    }
}

async fn read_plist(path: &Path) -> Result<Value, ToolError> {
    let path = path.to_string_lossy();
    let output = run_command_capture("plutil", &["-convert", "json", "-o", "-", &path]).await?;
    if !output.status.success() {
        return Err(ToolError::Sdk {
            sdk_kind: "host_service_plist_invalid".into(),
            message: format!("cannot read {path}: {}", output.stderr.trim()),
        });
    }
    serde_json::from_str(&output.stdout).map_err(|error| ToolError::Sdk {
        sdk_kind: "host_service_plist_invalid".into(),
        message: format!("cannot parse {path}: {error}"),
    })
}

/// The installer's label: its `LABBY_LAUNCHD_LABEL` override, else the default.
fn label_from(value: Option<String>) -> String {
    value
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| LABEL.to_string())
}

pub(super) async fn status() -> Result<HostServiceStatus, ToolError> {
    let label = label_from(std::env::var("LABBY_LAUNCHD_LABEL").ok());
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| ToolError::Sdk {
        sdk_kind: "host_service_home_unset".into(),
        message: "HOME is not set".into(),
    })?);
    let plist = home
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));
    let installed = plist.is_file();
    let settings = if installed {
        plist_settings(&read_plist(&plist).await?)
    } else {
        PlistSettings::default()
    };
    let labby_home = settings
        .labby_home
        .clone()
        .or_else(|| std::env::var_os("LABBY_HOME").map(PathBuf::from))
        .unwrap_or_else(|| home.join(".labby"));

    let uid = run_command("id", &["-u"]).await?;
    let output = run_command_capture(
        "launchctl",
        &["print", &format!("gui/{}/{label}", uid.stdout.trim())],
    )
    .await?;
    let loaded = output.status.success();
    if !loaded && output.status.code() != Some(LAUNCHCTL_NOT_FOUND) {
        return Err(ToolError::Sdk {
            sdk_kind: "host_service_launchctl_failed".into(),
            message: format!("launchctl print failed: {}", output.stderr.trim()),
        });
    }
    let stdout = if loaded { output.stdout.as_str() } else { "" };
    let state = print_field(stdout, "state").map(str::to_string);
    let exec_main_status = print_field(stdout, "last exit code")
        .and_then(|value| value.parse().ok())
        // A job killed by a signal reports it on its own line, not as an exit code.
        .or_else(|| print_field(stdout, "last terminating signal").map(|_| -1));

    let port = match settings.port {
        Some(port) => Ok(port),
        None => configured_local_port_at(&labby_home),
    };
    let (local_ready, local_ready_error) = match port {
        Ok(port) => match check_ready_at(&probe_host(settings.host.as_deref()), port).await {
            Ok(value) => (Some(value), None),
            Err(err) => (None, Some(err)),
        },
        Err(err) => (None, Some(err.user_message().to_string())),
    };
    Ok(HostServiceStatus {
        installed,
        load_state: Some(if loaded { "loaded" } else { "not-found" }.to_string()),
        active_state: Some(active_state(loaded, state.as_deref(), exec_main_status).to_string()),
        sub_state: state,
        main_pid: print_field(stdout, "pid").and_then(|value| value.parse().ok()),
        exec_main_status,
        unit_path: plist,
        process_exe: None,
        local_ready,
        local_ready_error,
        ready_owned_by_service: None,
        unfinished_change: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_matches_the_macos_installer_script() {
        let script = include_str!("../../../../../../scripts/install-macos-service.sh");
        assert!(script.contains(&format!("LABBY_LAUNCHD_LABEL:-{LABEL}}}")));
    }

    #[test]
    fn label_honors_the_installer_override() {
        assert_eq!(label_from(None), LABEL);
        assert_eq!(label_from(Some(" ".into())), LABEL);
        assert_eq!(label_from(Some("ai.example.n1".into())), "ai.example.n1");
    }

    #[test]
    fn reads_only_top_level_launchctl_print_fields() {
        let out = "gui/501/ai.dinglebear.labby = {\n\tactive count = 1\n\tstate = running\n\n\tendpoints = {\n\t\tpid = 7\n\t\tstate = active\n\t}\n\tpid = 42\n\tlast exit code = (never exited)\n}";
        assert_eq!(print_field(out, "state"), Some("running"));
        assert_eq!(print_field(out, "pid"), Some("42"));
        assert_eq!(print_field(out, "last exit code"), Some("(never exited)"));
        let not_running = "x = {\n\tstate = not running\n\tendpoints = {\n\t\tpid = 7\n\t}\n}";
        assert_eq!(print_field(not_running, "pid"), None);
        let killed = "x = {\n\tstate = not running\n\tlast terminating signal = Killed: 9\n}";
        assert_eq!(
            print_field(killed, "last terminating signal"),
            Some("Killed: 9")
        );
    }

    #[test]
    fn maps_launchd_state_to_systemd_active_state() {
        assert_eq!(active_state(true, Some("running"), None), "active");
        assert_eq!(active_state(true, Some("not running"), Some(1)), "failed");
        assert_eq!(
            active_state(true, Some("spawn scheduled"), None),
            "activating"
        );
        assert_eq!(active_state(true, Some("not running"), Some(0)), "inactive");
        assert_eq!(active_state(false, None, None), "inactive");
    }

    #[test]
    fn plist_settings_come_from_the_installed_agent() {
        let plist = serde_json::json!({
            "ProgramArguments": ["/bin/labby", "serve", "--host", "10.0.0.5", "--port", "9000"],
            "EnvironmentVariables": {"LABBY_HOME": "/Users/a/.labby-alt"}
        });
        assert_eq!(
            plist_settings(&plist),
            PlistSettings {
                host: Some("10.0.0.5".into()),
                port: Some(9000),
                labby_home: Some(PathBuf::from("/Users/a/.labby-alt")),
            }
        );
        assert_eq!(
            plist_settings(&serde_json::json!({})),
            PlistSettings::default()
        );
    }

    #[test]
    fn probe_host_uses_loopback_for_wildcard_binds() {
        assert_eq!(probe_host(None), "127.0.0.1");
        assert_eq!(probe_host(Some("0.0.0.0")), "127.0.0.1");
        assert_eq!(probe_host(Some("::")), "127.0.0.1");
        assert_eq!(probe_host(Some("10.0.0.5")), "10.0.0.5");
        assert_eq!(probe_host(Some("fd00::1")), "[fd00::1]");
    }
}
