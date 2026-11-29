//! macOS status for the per-user LaunchAgent that `labby setup --role server
//! --deployment native` installs through `scripts/install-macos-service.sh`.

use std::path::PathBuf;

use super::{HostServiceStatus, check_ready, configured_local_port_at, run_command};
use crate::dispatch::error::ToolError;

/// Must match `service_label` in `scripts/install-macos-service.sh`.
const LABEL: &str = "ai.dinglebear.labby";

fn print_field<'a>(output: &'a str, key: &str) -> Option<&'a str> {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix(" = "))
        .map(str::trim)
}

/// Map `launchctl print` state to the systemd ActiveState vocabulary.
fn active_state(loaded: bool, state: Option<&str>) -> &'static str {
    match (loaded, state) {
        (true, Some("running")) => "active",
        (true, _) => "activating",
        (false, _) => "inactive",
    }
}

pub(super) async fn status() -> Result<HostServiceStatus, ToolError> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| ToolError::Sdk {
        sdk_kind: "host_service_home_unset".into(),
        message: "HOME is not set".into(),
    })?);
    let labby_home = std::env::var_os("LABBY_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".labby"));
    let plist = home
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"));
    let uid = run_command("id", &["-u"]).await?;
    let job = run_command(
        "launchctl",
        &["print", &format!("gui/{}/{LABEL}", uid.stdout.trim())],
    )
    .await
    .ok()
    .filter(|output| output.status.success());
    let stdout = job.as_ref().map_or("", |output| output.stdout.as_str());
    let state = print_field(stdout, "state").map(str::to_string);
    let (local_ready, local_ready_error) = match configured_local_port_at(&labby_home) {
        Ok(port) => match check_ready(port).await {
            Ok(value) => (Some(value), None),
            Err(err) => (None, Some(err)),
        },
        Err(err) => (None, Some(err.user_message().to_string())),
    };
    Ok(HostServiceStatus {
        installed: plist.is_file(),
        load_state: Some(if job.is_some() { "loaded" } else { "not-found" }.to_string()),
        active_state: Some(active_state(job.is_some(), state.as_deref()).to_string()),
        sub_state: state,
        main_pid: print_field(stdout, "pid").and_then(|value| value.parse().ok()),
        exec_main_status: print_field(stdout, "last exit code")
            .and_then(|value| value.parse().ok()),
        unit_path: plist,
        process_exe: None,
        local_ready,
        local_ready_error,
        ready_owned_by_service: None,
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
    fn maps_launchctl_print_to_systemd_states() {
        let out = "gui/501/ai.dinglebear.labby = {\n\tstate = running\n\tpid = 42\n\tlast exit code = 0\n}";
        assert_eq!(print_field(out, "state"), Some("running"));
        assert_eq!(print_field(out, "pid"), Some("42"));
        assert_eq!(print_field(out, "last exit code"), Some("0"));
        assert_eq!(active_state(true, Some("running")), "active");
        assert_eq!(active_state(true, Some("waiting")), "activating");
        assert_eq!(active_state(false, None), "inactive");
    }
}
