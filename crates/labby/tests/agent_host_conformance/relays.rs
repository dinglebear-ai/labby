//! Another Labby, reached as a link, as a device over a stand-in for `ssh` and
//! as the one this Labby joined.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::peer::{Check, text};

/// Where the link's token is.
pub(crate) const LINK_TOKEN: &str = "OTHER_LABBY_TOKEN";
pub(crate) const LINK_PATH: &str = "/peers/other";
pub(crate) const DEVICE_PATH: &str = "/peers/dev";
pub(crate) const JOINED_PATH: &str = "/peers/main";

/// The config of the Labby that is joined, which gives it its name.
pub(crate) const MAIN: &str = "[agent_host]\nname = \"main\"\n";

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

/// Do an agent host action of the Labby at BASE.
async fn act(base: &str, token: &str, action: &str, params: Value) -> Check<Value> {
    let answer = reqwest::Client::new()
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
}

/// Ask for ACTION until READY says it is as it has to be.
async fn until(
    base: &str,
    token: &str,
    action: &str,
    ready: impl Fn(&Value) -> bool,
) -> Check<Value> {
    let mut last = Ok(Value::Null);
    for _ in 0..100 {
        last = act(base, token, action, json!({})).await;
        if last.as_ref().is_ok_and(&ready) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("{action} never got there: {last:?}"))
}

/// Add the device and wait until it is set up.
pub(crate) async fn add_device(base: &str, token: &str) -> Check {
    let device = json!({ "name": "dev", "ssh": "dev" });
    act(base, token, "agent_host.devices.add", device).await?;
    let ready = |listed: &Value| listed["devices"][0]["state"] == "ready";
    until(base, token, "agent_host.devices.list", ready).await?;
    Ok(())
}

/// Join the Labby at BASE to the one at MAIN, so that each opens the other's
/// agent host, and wait until they are connected.
pub(crate) async fn join(base: &str, token: &str, main: &str, main_token: &str) -> Check {
    const STATUS: &str = "agent_host.relay.status";
    // The relay of each starts in the background.
    until(main, main_token, STATUS, |_| true).await?;
    until(base, token, STATUS, |_| true).await?;
    let invite = json!({ "machine": "laptop", "accounts_only": false });
    let invite = act(main, main_token, "agent_host.relay.invite", invite).await?;
    let code = json!({ "code": invite["code"], "url": main, "accounts_only": false });
    act(base, token, "agent_host.relay.join", code).await?;
    let connected = |status: &Value| status["joined"]["state"] == "connected";
    until(base, token, STATUS, connected).await?;
    Ok(())
}
