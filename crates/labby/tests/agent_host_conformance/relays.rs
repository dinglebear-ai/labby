//! Another Labby, reached as a link and as a device over a stand-in for `ssh`.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::peer::{Check, text};

/// Where the link's token is.
pub(crate) const LINK_TOKEN: &str = "OTHER_LABBY_TOKEN";
pub(crate) const LINK_PATH: &str = "/peers/other";
pub(crate) const DEVICE_PATH: &str = "/peers/dev";

/// Runs here what Labby asks of a device: `install` and `token` of its setup
/// script, and a connection to one port.
const SSH: &str = r#"#!/bin/bash
for a; do
  [ "$previous" = -W ] && port=${a##*:}
  case "$a" in install|token) setup=$a ;; esac
  previous=$a
done
if [ -n "$port" ]; then
  exec 3<>"/dev/tcp/127.0.0.1/$port" || exit 255
  cat <&3 & cat >&3; wait; exit
fi
cat > /dev/null
case "$setup" in
  install) echo "ready 3.0.0 PORT inst_1 /made-up" ;;
  token) echo "token TOKEN" ;;
esac
"#;

/// Labby's config with a link to the Labby at BASE.
pub(crate) fn link_to(base: &str) -> String {
    format!(
        "[[upstream]]\nname = \"other\"\nenabled = true\nurl = \"{base}/mcp\"\nbearer_token_env = \"{LINK_TOKEN}\"\n"
    )
}

/// A `PATH` whose `ssh`, written to DIRECTORY, reaches the Labby at BASE.
pub(crate) fn ssh_to(directory: &Path, base: &str, token: &str) -> Check<OsString> {
    use std::os::unix::fs::PermissionsExt as _;

    let port = base.rsplit(':').next().ok_or("an address without a port")?;
    let script = SSH.replace("PORT", port).replace("TOKEN", token);
    let program = directory.join("ssh");
    std::fs::write(&program, script).map_err(text)?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).map_err(text)?;
    let before = std::env::var_os("PATH").unwrap_or_default();
    let all = std::iter::once(directory.to_path_buf()).chain(std::env::split_paths(&before));
    std::env::join_paths(all).map_err(text)
}

/// Add the device and wait until it is set up.
pub(crate) async fn add_device(http: &reqwest::Client, base: &str, token: &str) -> Check {
    let act = async |action: &str, params: Value| -> Check<Value> {
        let action = format!("agent_host.devices.{action}");
        let answer = http
            .post(format!("{base}/v1/agent-host"))
            .bearer_auth(token)
            .json(&json!({ "action": action, "params": params }))
            .send()
            .await
            .map_err(text)?;
        let status = answer.status();
        let body: Value = answer.json().await.map_err(text)?;
        if status.is_success() {
            Ok(body)
        } else {
            Err(format!("{action}: {status} {body}"))
        }
    };
    act("add", json!({ "name": "dev", "ssh": "dev" })).await?;
    let mut listed = Value::Null;
    for _ in 0..100 {
        listed = act("list", json!({})).await?;
        if listed["devices"][0]["state"] == "ready" {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("the device was not set up: {listed}"))
}
