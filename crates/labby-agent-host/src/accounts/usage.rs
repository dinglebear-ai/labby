//! How much of its plan an account has used.
//!
//! - **Codex** is asked each time: `codex app-server` in the account's own
//!   `CODEX_HOME` answers `account/rateLimits/read` without spending a message.
//! - **Claude** is not asked: the login Labby stores (`claude setup-token`) can
//!   run a chat but not read its plan's usage. Its adapter reports the limits
//!   while a chat runs, under `_meta` of a `session/update`, so Labby keeps the
//!   last report of each window, in memory, until that window resets.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};

use crate::AccountId;

const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// How long Codex may take to stop once its input closed.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
/// Most a Codex answer, and what comes before it, may take up.
const MAX_OUTPUT_BYTES: u64 = 1024 * 1024;
/// Where `claude-agent-acp` puts Claude Code's `rate_limit_info`.
const CLAUDE_REPORT: &str = "/update/_meta/_claude~1rateLimit";
/// The plan windows Claude Code names, in display order.
const CLAUDE_WINDOWS: &[(&str, &str)] = &[
    ("five_hour", "5-hour"),
    ("seven_day", "Weekly"),
    ("seven_day_overage_included", "Weekly with extra usage"),
    ("seven_day_opus", "Weekly, Opus"),
    ("seven_day_sonnet", "Weekly, Sonnet"),
];

/// What an account has used of its plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountUsage {
    /// The account.
    pub account_id: AccountId,
    /// Its limits. Empty when they are not known: `message` then says why.
    pub windows: Vec<UsageWindow>,
    /// What the windows do not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// One limit, such as the weekly one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageWindow {
    /// Its name for people.
    pub name: String,
    /// How much is used. `None` when the provider did not say.
    pub used_percent: Option<f64>,
    /// Whether the provider refuses more work until it resets.
    pub limit_reached: bool,
    /// When it starts over.
    pub resets_at: Option<jiff::Timestamp>,
    /// When the provider said this.
    pub read_at: jiff::Timestamp,
}

/// `(windows, message)`, the parts of [`AccountUsage`] a provider fills.
pub(super) type Reading = (Vec<UsageWindow>, Option<String>);

/// The last report of each Claude account's windows, by the window's own name.
#[derive(Clone, Default)]
pub(super) struct ClaudeReports(Arc<Mutex<HashMap<AccountId, BTreeMap<String, UsageWindow>>>>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeWindow {
    status: Option<String>,
    /// A fraction: 0.9 is 90%.
    utilization: Option<f64>,
    /// Unix seconds.
    resets_at: Option<f64>,
}

impl ClaudeReports {
    /// Keep what `params` of a `session/update` says of `account`'s limits.
    pub(super) fn note(&self, account: &AccountId, params: &Value) {
        let Some(report) = params.pointer(CLAUDE_REPORT) else {
            return;
        };
        let read_at = jiff::Timestamp::now();
        let named = report["rateLimitType"].as_str();
        let mut windows = BTreeMap::new();
        for (kind, name) in CLAUDE_WINDOWS {
            let mut fields = report["unifiedWindows"][kind].clone();
            // The window the report is about has its own fields at the top.
            if named == Some(kind) {
                if !fields.is_object() {
                    fields = json!({});
                }
                for key in ["status", "utilization", "resetsAt"] {
                    if !report[key].is_null() {
                        fields[key] = report[key].clone();
                    }
                }
            }
            let Ok(window) = serde_json::from_value::<ClaudeWindow>(fields) else {
                continue;
            };
            // Without a reset time nothing would say when it is out of date.
            let Some(resets_at) = window.resets_at.and_then(unix_seconds) else {
                continue;
            };
            windows.insert(
                (*kind).to_owned(),
                UsageWindow {
                    name: (*name).to_owned(),
                    used_percent: window.utilization.and_then(|used| percent(used * 100.0)),
                    limit_reached: window.status.as_deref() == Some("rejected"),
                    resets_at: Some(resets_at),
                    read_at,
                },
            );
        }
        if !windows.is_empty() {
            self.lock()
                .entry(account.clone())
                .or_default()
                .extend(windows);
        }
    }

    /// Forget `account`: it is gone, or signed in to another login.
    pub(super) fn forget(&self, account: &AccountId) {
        self.lock().remove(account);
    }

    pub(super) fn read(&self, account: &AccountId) -> Reading {
        let now = jiff::Timestamp::now();
        let reports = self.lock();
        let kept = reports.get(account);
        let windows: Vec<_> = CLAUDE_WINDOWS
            .iter()
            .filter_map(|(kind, _)| kept?.get(*kind))
            .filter(|window| window.resets_at.is_some_and(|at| at > now))
            .cloned()
            .collect();
        let message = windows.is_empty().then(|| {
            "not known yet; Claude reports its limits while a chat runs under this account".into()
        });
        (windows, message)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<AccountId, BTreeMap<String, UsageWindow>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Ask Codex about the account whose home is `home`.
pub(super) async fn codex(program: &Path, home: &Path) -> Reading {
    if !home.join(super::codex::LOGIN_FILE).is_file() {
        return (Vec::new(), Some("not signed in".into()));
    }
    match tokio::time::timeout(READ_TIMEOUT, ask_codex(program, home)).await {
        Ok(Ok(Ok(answer))) => codex_reading(&answer),
        Ok(Ok(Err(error))) => {
            // Its text is the provider's, so only the code is logged.
            tracing::warn!(code = %error["code"], "codex did not give an account's usage");
            unknown("Codex could not say; check that the account is still signed in")
        }
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            unknown("`codex` is not installed or not on PATH")
        }
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not read an account's usage from codex");
            unknown("could not ask Codex")
        }
        Err(_) => unknown("Codex did not answer in time"),
    }
}

fn unknown(why: &str) -> Reading {
    (Vec::new(), Some(why.to_owned()))
}

/// The result of `account/rateLimits/read`, or the error Codex answered with.
async fn ask_codex(program: &Path, home: &Path) -> std::io::Result<Result<Value, Value>> {
    let mut child = super::codex::command(program, home)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let closed = || std::io::Error::from(std::io::ErrorKind::BrokenPipe);
    let mut stdin = child.stdin.take().ok_or_else(closed)?;
    let stdout = child.stdout.take().ok_or_else(closed)?;
    let mut lines = BufReader::new(stdout.take(MAX_OUTPUT_BYTES)).lines();

    let client = json!({ "name": "labby", "version": env!("CARGO_PKG_VERSION") });
    for message in [
        json!({ "id": 1, "method": "initialize", "params": { "clientInfo": client } }),
        json!({ "method": "initialized" }),
        json!({
            "id": 2,
            "method": "account/rateLimits/read",
            "params": { "excludeResetCreditDetails": true },
        }),
    ] {
        stdin.write_all(format!("{message}\n").as_bytes()).await?;
    }
    stdin.flush().await?;

    let answer = loop {
        let line = lines.next_line().await?.ok_or_else(closed)?;
        // Notifications come in between, and Codex may print other lines.
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message.get("method").is_some() {
            continue;
        }
        let failed = message.get("error").is_some();
        match message["id"].as_u64() {
            Some(1) if failed => break Err(message["error"].take()),
            Some(2) if failed => break Err(message["error"].take()),
            Some(2) => break Ok(message["result"].take()),
            _ => {}
        }
    };
    // Codex stops when its input closes. `codex` can be a script around the
    // real program, which a kill alone would leave running.
    drop(stdin);
    drop(lines);
    tokio::time::timeout(STOP_TIMEOUT, child.wait()).await.ok();
    Ok(answer)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexBucket {
    limit_name: Option<String>,
    primary: Option<CodexWindow>,
    secondary: Option<CodexWindow>,
    rate_limit_reached_type: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexWindow {
    used_percent: f64,
    resets_at: Option<f64>,
    window_duration_mins: Option<u64>,
}

/// One bucket of limits as Codex sends it; `rateLimitsByLimitId` has them all,
/// and an older Codex sends only `rateLimits`.
fn codex_reading(answer: &Value) -> Reading {
    let read_at = jiff::Timestamp::now();
    let buckets: Vec<&Value> = match answer["rateLimitsByLimitId"].as_object() {
        Some(all) if !all.is_empty() => all.values().collect(),
        _ => vec![&answer["rateLimits"]],
    };
    let mut windows = Vec::new();
    let mut reached = answer["ordinaryUsageAllowed"] == json!(false);
    for bucket in buckets {
        let Ok(bucket) = serde_json::from_value::<CodexBucket>(bucket.clone()) else {
            continue;
        };
        // One model's own limit does not stop the others.
        reached |= bucket.limit_name.is_none() && bucket.rate_limit_reached_type.is_some();
        for window in [bucket.primary, bucket.secondary].into_iter().flatten() {
            let length = window_name(window.window_duration_mins);
            windows.push(UsageWindow {
                name: match &bucket.limit_name {
                    Some(limit) => format!("{length}, {limit}"),
                    None => length,
                },
                used_percent: percent(window.used_percent),
                limit_reached: window.used_percent >= 100.0,
                resets_at: window.resets_at.and_then(unix_seconds),
                read_at,
            });
        }
    }
    let message = if reached && !windows.iter().any(|window| window.limit_reached) {
        Some("Codex says this account has reached a limit".to_owned())
    } else if windows.is_empty() {
        Some("Codex named no limits for this account".to_owned())
    } else {
        None
    };
    (windows, message)
}

fn window_name(minutes: Option<u64>) -> String {
    match minutes {
        Some(10_080) => "Weekly".to_owned(),
        Some(minutes) if minutes > 0 && minutes % 1440 == 0 => format!("{}-day", minutes / 1440),
        Some(minutes) if minutes > 0 && minutes % 60 == 0 => format!("{}-hour", minutes / 60),
        Some(minutes) if minutes > 0 => format!("{minutes}-minute"),
        _ => "Limit".to_owned(),
    }
}

fn percent(used: f64) -> Option<f64> {
    used.is_finite()
        .then(|| (used.max(0.0) * 10.0).round() / 10.0)
}

fn unix_seconds(seconds: f64) -> Option<jiff::Timestamp> {
    // A float cast saturates, and `from_second` refuses what is out of range.
    #[allow(clippy::cast_possible_truncation)]
    let seconds = seconds.is_finite().then_some(seconds as i64)?;
    jiff::Timestamp::from_second(seconds).ok()
}

#[cfg(test)]
mod tests;
